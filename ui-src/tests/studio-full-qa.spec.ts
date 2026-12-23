// Full Studio QA (#217 Package 2): every workspace against one synthetic,
// read-only fleet, plus the cross-cutting checks a release must pass —
// phone and zoomed widths, keyboard focus return, browser history, refresh
// with an open trace, Doctor feedback, themes and reduced motion.
//
// Run against the Vite preview (default) or the Rust binary serving its
// embedded bundle: KEEL_BASE_URL=http://127.0.0.1:<port> pnpm test:visual.
// Either way every /api request is answered from fixtures; nothing reaches a
// live host.
import { expect, test, type Page } from "@playwright/test";
import { locatorContrast as contrast } from "./fixtures/contrast";
import { pinFromRow, workerDetail } from "./fixtures/workers";
import { floorEvidence, serveFloor } from "./fixtures/floor";
import {
  ALERTS,
  DISPATCH_WITHOUT_HOST,
  CATALOG,
  fullQa,
  sampled,
  serveFleet,
  unsampled,
} from "./fixtures/full-qa";

type Json = Record<string, unknown>;
const GIB = 1024 ** 3;

const ROUTES = [
  ["overview", "Overview"],
  ["floor", "Floor"],
  ["machines", "Machines"],
  ["network", "Network"],
  ["workers", "Workers"],
  ["tracing", "Tracing"],
  ["method", "Method"],
  ["projects", "Projects"],
  ["decisions", "Decisions"],
  ["security", "Security"],
] as const;

const region = (page: Page, name: string) =>
  page.getByRole("region", { name, exact: true });
const drawer = (page: Page) => page.locator("#drawer");
const overflowX = (page: Page) =>
  page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
const setTheme = (page: Page, theme: string) =>
  page.addInitScript(
    (value) => localStorage.setItem("keel.theme", value),
    theme,
  );

/** Every POST the page sends, by path and body. */
function recordPosts(page: Page) {
  const posts: { path: string; body: unknown }[] = [];
  page.on("request", (request) => {
    if (request.method() === "POST")
      posts.push({
        path: new URL(request.url()).pathname,
        body: request.postDataJSON(),
      });
  });
  return posts;
}

/** The status host reports, with per-host metric overrides or an error. */
function hostReports(over: Record<string, Json | string>) {
  const base = (fullQa.status as { status: { hosts: Json[] } }).status.hosts;
  return {
    ...(fullQa.status as Json),
    status: {
      hosts: base.map((host) => {
        const change = over[host.id as string];
        if (typeof change === "string") return { id: host.id, error: change };
        const data = host.data as { metrics: Json };
        return change
          ? {
              ...host,
              data: { ...data, metrics: { ...data.metrics, ...change } },
            }
          : host;
      }),
    },
  };
}

// ─── Overview ────────────────────────────────────────────────────────────

test.describe("Overview", () => {
  test("a complete fleet leads with the next action and every summary", async ({
    page,
  }) => {
    await serveFleet(page);
    await page.goto("/#/overview");
    const overview = region(page, "Overview");
    await expect(overview.getByRole("heading", { level: 1 })).toHaveText(
      "Needs you · 2",
    );
    await overview.getByRole("button", { name: "Review", exact: true }).click();
    await expect(page).toHaveURL(/#\/decisions$/);
    await page.goBack();
    const summary = overview.getByRole("region", { name: "Control summary" });
    await expect(
      summary.getByRole("button", { name: /^Machines/ }),
    ).toContainText("2/2 online");
    await expect(summary.getByRole("button", { name: /^Quota/ })).toContainText(
      "72%",
    );
  });

  test("a partial fleet names the offline machine instead of a green verdict", async ({
    page,
  }) => {
    await serveFleet(page, {
      status: hostReports({ builder: "ssh timeout" }),
      decisions: { items: [], generated_utc: "2026-12-18T12:00:00Z" },
    });
    await page.goto("/#/overview");
    const overview = region(page, "Overview");
    await expect(overview.getByRole("heading", { level: 1 })).not.toHaveText(
      "All clear",
    );
    const summary = overview.getByRole("region", { name: "Control summary" });
    await expect(
      summary.getByRole("button", { name: /^Machines/ }),
    ).toContainText("1/2 online");
    await expect(
      overview.getByRole("button", { name: /^builder\b/ }),
    ).toContainText("Offline");
  });

  test("no workers and unreported quota read as two different facts", async ({
    page,
  }) => {
    await serveFleet(page, {
      workers: { workers: [] },
      quota: { status: "ok", providers: [] },
    });
    await page.goto("/#/overview");
    const summary = region(page, "Overview").getByRole("region", {
      name: "Control summary",
    });
    const workers = summary.getByRole("button", { name: /^Workers/ });
    const quota = summary.getByRole("button", { name: /^Quota/ });
    await expect(quota).toContainText("Not reported");
    // A reported, empty roster is a count; missing quota is a gap.
    await expect(workers).not.toContainText("Not reported");
    await expect(workers).toContainText("0 workers");
  });

  test("advisory swap and native memory pressure stay distinct (Spec 20)", async ({
    page,
  }) => {
    await serveFleet(page, {
      status: hostReports({
        studio: { active_memory_pressure: true },
        builder: { swap_used_bytes: 6 * GIB },
      }),
    });
    await page.goto("/#/overview");
    const overview = region(page, "Overview");
    const studio = overview.getByRole("button", { name: /^studio\b/ });
    await expect(studio).toContainText("Memory pressure");
    await expect(
      studio.getByRole("button", { name: "Free up memory" }),
    ).toBeVisible();
    const builder = overview.getByRole("button", { name: /^builder\b/ });
    await expect(builder).toContainText("Swap high");
    await expect(
      builder.getByRole("button", { name: "Review swap" }),
    ).toBeVisible();
    await expect(
      builder.getByRole("button", { name: /Free up|Review options/ }),
    ).toHaveCount(0);
  });
});

// ─── Workers ─────────────────────────────────────────────────────────────

test.describe("Workers", () => {
  test("filters by machine and state, and inspects one worker", async ({
    page,
  }) => {
    await serveFleet(page);
    await page.goto("/#/workers");
    const workers = region(page, "Workers");
    const rows = workers.locator(".worker-row:visible");
    await expect(rows).toHaveCount(5);
    await workers
      .getByRole("combobox", { name: "Machine" })
      .selectOption("builder");
    await expect(rows).toHaveCount(3);
    await workers
      .getByRole("group", { name: "Filter workers" })
      .getByRole("button", { name: /^Needs you/ })
      .click();
    await expect(rows).toHaveCount(1);
    await rows.locator(".worker-summary").click();
    await expect(
      workerDetail(page).getByRole("heading", {
        name: "Asks about the migration",
      }),
    ).toBeVisible();
  });

  test("an unavailable roster says so instead of showing no workers", async ({
    page,
  }) => {
    await serveFleet(page, { workers: null });
    await page.goto("/#/workers");
    const workers = region(page, "Workers");
    await expect(workers).toContainText(/unavailable|couldn't|could not/i);
    await expect(workers.locator("tbody tr")).toHaveCount(0);
  });

  test("the launch picker explains what this server cannot do and returns focus", async ({
    page,
  }) => {
    const posts = recordPosts(page);
    await serveFleet(page, {
      actions: [DISPATCH_WITHOUT_HOST, ...CATALOG.slice(1)] as unknown as Json,
    });
    await page.goto("/#/workers");
    const launcher = region(page, "Workers").getByRole("button", {
      name: "Start a worker",
    });
    for (const close of ["Escape", "Cancel"]) {
      await launcher.click();
      const picker = page.getByRole("dialog", { name: "Start a worker" });
      await expect(
        picker.getByRole("radio", { name: /builder/ }),
      ).toBeDisabled();
      await expect(
        picker.getByText(/starts workers on this machine only/),
      ).toBeVisible();
      await expect(
        picker.getByRole("radio", { name: /New worktree/ }),
      ).toBeDisabled();
      await expect(
        picker.getByText(
          "This Keel server can't create a worktree for a worker yet.",
        ),
      ).toBeVisible();
      if (close === "Escape") await page.keyboard.press("Escape");
      else await picker.getByRole("button", { name: "Cancel" }).click();
      await expect(picker).toBeHidden();
      await expect(launcher).toBeFocused();
    }
    expect(posts).toEqual([]);
  });

  test("watching a worker never takes control of it", async ({ page }) => {
    const posts = recordPosts(page);
    await serveFleet(page);
    await page.goto("/#/workers");
    const row = page.getByRole("row", { name: /Build the parser/ });
    await row.locator(".worker-summary").click();
    // Control is its own button in the detail, never automatic.
    const detail = workerDetail(page);
    await expect(detail.locator(".ctrl-pill")).toHaveText("Agent driving");
    await expect(
      detail.getByRole("button", { name: /^Take (control|over)/ }),
    ).toBeVisible();
    await detail.getByRole("button", { name: "Close worker detail" }).click();
    await pinFromRow(page, row);
    await expect(
      page.getByRole("complementary", { name: "Watching 1 agent" }),
    ).toBeVisible();
    expect(posts.filter((post) => /takeover|control/.test(post.path))).toEqual(
      [],
    );
  });
});

// ─── Decisions ───────────────────────────────────────────────────────────

test.describe("Decisions", () => {
  const plan = {
    plan_id: "plan-qa",
    action_id: "mcp.proposal_decide",
    summary: "Record approval for proposal p1",
    blast_radius: "Records a decision; applies nothing",
    expires_utc: "2026-12-19T13:00:00Z",
  };

  test("a card shows target and effect, and its action leads, not a CLI command", async ({
    page,
  }) => {
    await serveFleet(page);
    await page.goto("/#/decisions");
    const card = page.getByRole("article", {
      name: "Pin the retry budget on the builder pool",
    });
    await expect(card).toContainText("Target · builder");
    await expect(
      card.getByRole("radio", { name: /Approve.*Apply the change separately/ }),
    ).toBeChecked();
    const buttons = card.getByRole("button");
    await expect(buttons.first()).toHaveText("Approve");
    const pressure = page.getByRole("article", {
      name: "builder: swap is high",
    });
    await expect(pressure.getByText("keel housekeep")).toBeHidden();
  });

  test("Cancel sends nothing; Confirm runs once and reports the outcome", async ({
    page,
  }) => {
    const posts = recordPosts(page);
    await serveFleet(page, {
      "actions/plan": plan,
      "actions/confirm": { status: "succeeded", summary: "Approval recorded" },
    });
    await page.goto("/#/decisions");
    const card = page.getByRole("article", {
      name: "Pin the retry budget on the builder pool",
    });
    await card.getByRole("button", { name: "Approve" }).click();
    const confirm = drawer(page).locator("button.confirm-button");
    await expect(confirm).toBeVisible();
    await expect(drawer(page)).toContainText(
      "Nothing changes until you continue.",
    );
    await drawer(page).getByRole("button", { name: "Cancel" }).click();
    await expect(drawer(page)).not.toHaveClass(/is-open/);
    expect(posts.map((post) => post.path)).toEqual(["/api/actions/plan"]);

    await card.getByRole("button", { name: "Approve" }).click();
    await confirm.click();
    await expect(drawer(page)).toContainText(/Done|Approval recorded/);
    expect(
      posts.filter((post) => post.path === "/api/actions/confirm"),
    ).toHaveLength(1);
  });

  test("an expired preview says so and offers Retry", async ({ page }) => {
    let confirms = 0;
    await serveFleet(page, { "actions/plan": plan });
    await page.route("**/api/actions/confirm", (route) => {
      confirms += 1;
      return confirms === 1
        ? route.fulfill({ status: 410, json: { error: "plan expired" } })
        : route.fulfill({ json: { status: "succeeded" } });
    });
    await page.goto("/#/decisions");
    await page
      .getByRole("article", {
        name: "Pin the retry budget on the builder pool",
      })
      .getByRole("button", { name: "Approve" })
      .click();
    await drawer(page).locator("button.confirm-button").click();
    const status = drawer(page).locator(".plan-status");
    await expect(status).toContainText("Not delivered");
    await expect(status).toContainText("The preview may have expired");
    await status.getByRole("button", { name: "Retry" }).click();
    await expect(status).toContainText("Done");
    expect(confirms).toBe(2);
  });
});

// ─── Floor ───────────────────────────────────────────────────────────────

// Map states, keyboard access and layers are covered by wave2-floor.spec.ts.
test.describe("Floor", () => {
  test("a fleet with no tracing exporters still draws the map", async ({
    page,
  }) => {
    // Older or partial snapshots may omit export_from; the map must not hang
    // on "Loading your machines…".
    const evidence = floorEvidence() as { shell: Json };
    const shell = evidence.shell as { topology: { tracing: Json } };
    const { export_from: _omit, ...tracing } = shell.topology.tracing;
    await serveFloor(page, {
      ...evidence,
      shell: { ...shell, topology: { ...shell.topology, tracing } },
    });
    await page.goto("/#/floor");
    await expect(
      region(page, "Floor").getByRole("button", { name: "station, Healthy" }),
    ).toBeVisible();
    await expect(page.getByText("Loading your machines…")).toHaveCount(0);
  });

  test("scroll regions on a phone are labelled and stay inside the screen", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await serveFloor(page);
    await page.goto("/#/floor");
    await expect(
      region(page, "Floor").getByRole("button", { name: "station, Healthy" }),
    ).toBeInViewport();
    const scrollers = await page.evaluate(() =>
      [...document.querySelectorAll("#floor *")]
        .filter((el) => {
          const style = getComputedStyle(el);
          return (
            /(auto|scroll)/.test(style.overflowX + style.overflowY) &&
            (el.scrollWidth > el.clientWidth + 1 ||
              el.scrollHeight > el.clientHeight + 1)
          );
        })
        .map((el) => ({
          label:
            el.getAttribute("aria-label") ??
            el.getAttribute("aria-labelledby") ??
            "",
          focusable: (el as HTMLElement).tabIndex >= 0,
          right: el.getBoundingClientRect().right,
        })),
    );
    for (const scroller of scrollers) {
      expect(scroller.label).not.toBe("");
      expect(scroller.focusable).toBe(true);
      expect(scroller.right).toBeLessThanOrEqual(391);
    }
    expect(await overflowX(page)).toBeLessThanOrEqual(0);
  });
});

// ─── Tracing ─────────────────────────────────────────────────────────────

test.describe("Tracing", () => {
  test("a selected trace survives R and Refresh, and missing timing is named", async ({
    page,
  }) => {
    await serveFleet(page);
    await page.goto("/#/tracing");
    const tracing = region(page, "Tracing");
    const failed = tracing.getByRole("button", {
      name: /^Failed Migrate the billing schema/,
    });
    await failed.click();
    await expect(failed).toHaveAttribute("aria-pressed", "true");
    await expect(
      tracing.getByRole("heading", { name: "Migrate the billing schema" }),
    ).toBeVisible();
    await expect(tracing).toContainText("Missing start times");
    const traces = page.waitForRequest((request) =>
      new URL(request.url()).pathname.startsWith("/api/traces"),
    );
    await page.locator("body").click({ position: { x: 5, y: 300 } });
    await page.keyboard.press("r");
    await traces;
    await expect(failed).toHaveAttribute("aria-pressed", "true");
    await page.getByRole("button", { name: "Refresh", exact: true }).click();
    await expect(failed).toHaveAttribute("aria-pressed", "true");
    await expect(
      tracing.getByRole("heading", { name: "Migrate the billing schema" }),
    ).toBeVisible();
    await expect(
      tracing.getByRole("button", { name: "Pin to Eval" }),
    ).toBeVisible();
    await expect(tracing).toContainText("Secrets hidden");
  });

  test("a failed trace source can be retried without a reload", async ({
    page,
  }) => {
    await serveFleet(page, { traces: null });
    await page.goto("/#/tracing");
    const tracing = region(page, "Tracing");
    const timeline = tracing.getByRole("article", { name: "Run timeline" });
    await expect(timeline).toContainText(/unavailable|could not|couldn't/i);
    await serveFleet(page);
    await page.getByRole("button", { name: "Refresh", exact: true }).click();
    await expect(
      tracing.getByRole("button", {
        name: /^Failed Migrate the billing schema/,
      }),
    ).toBeVisible();
  });

  test("an unconfigured pipeline teaches setup instead of failing", async ({
    page,
  }) => {
    await serveFleet(page, {
      tracing: { status: "unconfigured" },
      traces: { status: "unconfigured", traces: [] },
    });
    await page.goto("/#/tracing");
    const tracing = region(page, "Tracing");
    await expect(tracing).not.toContainText(/error|failed to/i);
    await expect(
      tracing.getByRole("button", { name: /Set up|Setup/ }).first(),
    ).toBeVisible();
  });
});

// ─── Method ──────────────────────────────────────────────────────────────

test.describe("Method", () => {
  test("each mode has one clear action and changes go through a reviewed plan", async ({
    page,
  }) => {
    const posts = recordPosts(page);
    await serveFleet(page, {
      "actions/plan": {
        plan_id: "plan-exp",
        action_id: "experiment.run",
        summary: "Run paired experiment",
        blast_radius: "Runs an isolated OFF/ON comparison",
        expires_utc: "2026-12-19T13:00:00Z",
      },
    });
    await page.goto("/#/method");
    const method = region(page, "Method");
    const modes = method.getByRole("group", { name: "Method views" });
    await expect(
      modes.getByRole("button", { name: "Method & Skills" }),
    ).toHaveAttribute("aria-pressed", "true");
    const experiments = method.getByRole("article", { name: "Experiments" });
    await experiments.getByRole("button", { name: "Run experiment" }).click();
    await expect(drawer(page)).toHaveClass(/is-open/);
    await expect(drawer(page).locator("button.confirm-button")).toBeVisible();
    expect(posts.map((post) => post.path)).toEqual(["/api/actions/plan"]);
    await drawer(page).getByRole("button", { name: "Cancel" }).click();
    for (const mode of ["Memory", "Coordinator"]) {
      await modes.getByRole("button", { name: mode }).click();
      await expect(modes.getByRole("button", { name: mode })).toHaveAttribute(
        "aria-pressed",
        "true",
      );
    }
    expect(posts.some((post) => post.path === "/api/actions/confirm")).toBe(
      false,
    );
  });
});

test.describe("Method pack", () => {
  const pack = {
    l0_line_budget: 100,
    estimated_l0_lines: 40,
    estimated_l0_tokens: 520,
    categories: [
      {
        id: "rules",
        label: "Rules",
        assets: [
          {
            id: "rules-core",
            name: "Core rules",
            summary: "Engineering defaults",
            l0_lines: 40,
            selected: true,
            installed: true,
          },
        ],
      },
    ],
  };
  const state = {
    config_path: "/home/example/.config/keel/fleet.yaml",
    display_config_path: "~/.config/keel/fleet.yaml",
    config_exists: true,
    config_digest: "digest-qa",
    hosts: [{ id: "studio", profile: "laptop", connection_kind: "local" }],
    tracing: { configured: true, export_from: [] },
    schedules: { count: 0, presets_configured: [], items: [] },
    method: {
      configured: true,
      kit_root: "~/workspace/method-kit",
      effective_kit_root: "~/workspace/method-kit",
      skill_roots: [],
      detected_kits: [],
      pack,
    },
  };

  test("the scanned kit is named, one action previews it, and nothing applies unreviewed", async ({
    page,
  }) => {
    const posts = recordPosts(page);
    await serveFleet(page, {
      "setup/state": state,
      tracing: { status: "unconfigured" },
      traces: { status: "unconfigured", traces: [] },
      "actions/plan": {
        plan_id: "plan-pack",
        action_id: "setup.method_pack",
        summary: "Compose Method Pack",
        command_preview: "keel setup method-pack --dry-run",
        affected_paths: [],
        expires_utc: "2026-12-19T13:00:00Z",
      },
    });
    await page.goto("/#/tracing");
    await region(page, "Tracing")
      .getByRole("button", { name: "Set up tracing", exact: true })
      .first()
      .click();
    const hub = page.getByRole("dialog", { name: "Configure Keel Studio" });
    await hub.getByRole("tab", { name: /Method/ }).click();
    await expect(hub.getByText("Assets scanned from")).toBeVisible();
    const actions = hub.getByRole("contentinfo", { name: "Setup Hub actions" });
    await expect(
      actions.getByRole("button", { name: "Preview Method Pack" }),
    ).toBeVisible();
    // A different root has not been scanned: its old assets cannot be
    // previewed, so the one action becomes the root change itself.
    const root = hub.getByRole("textbox", { name: /Method kit root/ });
    await root.fill("~/other-kit");
    await expect(hub.getByText(/Preview and apply the root/)).toBeVisible();
    await expect(
      actions.getByRole("button", { name: "Preview Method Pack" }),
    ).toHaveCount(0);
    await expect(
      actions.getByRole("button", { name: "Preview Method Plan" }),
    ).toBeVisible();
    expect(
      posts.filter((post) => post.path === "/api/actions/confirm"),
    ).toEqual([]);
  });
});

// ─── Projects ────────────────────────────────────────────────────────────

test.describe("Projects", () => {
  test("filters, Factory scope and the catalog guide return focus", async ({
    page,
  }) => {
    await serveFleet(page);
    await page.goto("/#/projects");
    const projects = region(page, "Projects");
    const filters = projects.getByRole("group", { name: "Filter projects" });
    await filters.getByRole("button", { name: /^Needs attention/ }).click();
    await expect(projects.getByRole("status").first()).toContainText("3");
    await filters.getByRole("button", { name: /^All/ }).click();
    const create = projects.getByRole("button", {
      name: "Create catalog entry for payments-api",
    });
    await create.click();
    await expect(drawer(page)).toHaveClass(/is-open/);
    await page.keyboard.press("Escape");
    await expect(drawer(page)).not.toHaveClass(/is-open/);
    await expect(create).toBeFocused();
    await create.click();
    await drawer(page).getByRole("button", { name: "Close" }).click();
    await expect(create).toBeFocused();
  });

  test("Worktrees never claims 'none stale' for a machine it could not scan", async ({
    page,
  }) => {
    await serveFleet(page, {
      inspect: {
        inspect: {
          hosts: [
            { id: "studio", finding_groups: {}, error_count: 0 },
            // The Rust server's shape for a host it could not reach.
            {
              id: "builder",
              unavailable: true,
              unavailable_reason: "ssh_unreachable",
              error: "ssh timeout",
            },
          ],
        },
      },
    });
    await page.goto("/#/projects");
    const projects = region(page, "Projects");
    await projects.getByRole("tab", { name: /^Worktrees/ }).click();
    await expect(projects).not.toContainText("none stale or broken");
    await expect(projects).toContainText(
      /not scanned|scan incomplete|Not checked/,
    );
  });

  test("code health stays separate from context and consent", async ({
    page,
  }) => {
    await serveFleet(page);
    await page.goto("/#/projects");
    const card = page.locator(".proj", { hasText: "payments-api" });
    await expect(card.getByText("Needs context hub")).toBeVisible();
    await card.getByRole("button", { name: /^Details/ }).click();
    await expect(card).toContainText("One check script");
  });

  test("a Factory scope filters projects and the choice is reachable on a phone", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 320, height: 720 });
    await serveFleet(page, {
      factories: {
        factories: [
          { id: "payments", label: "Payments", projects: ["payments-api"] },
        ],
      },
    });
    await page.goto("/#/projects");
    const scope = page.getByRole("combobox", { name: "Project factory" });
    await expect(scope).toBeInViewport({ ratio: 1 });
    expect(await overflowX(page)).toBeLessThanOrEqual(0);
  });
});

// ─── Machines ────────────────────────────────────────────────────────────

test.describe("Machines", () => {
  test("Add machine never presents a preview as applied, and closes back to its launcher", async ({
    page,
  }) => {
    const posts = recordPosts(page);
    await serveFleet(page, { "hosts/discover": { candidates: [], notes: [] } });
    await page.goto("/#/machines");
    const launcher = region(page, "Machines").getByRole("button", {
      name: "Add machine",
    });
    for (const close of ["Escape", "Close"]) {
      await launcher.click();
      const modal = page.getByRole("dialog", { name: "Add machine" });
      await expect(
        modal.getByRole("radio", {
          name: /Enable live updates \(recommended\)/,
        }),
      ).toBeChecked();
      await modal.getByRole("radio", { name: /Use plain SSH only/ }).check();
      await expect(modal).not.toContainText(/Live updates are on/);
      await expect(modal).not.toContainText(/Applied|Added to fleet/);
      if (close === "Escape") await page.keyboard.press("Escape");
      else await modal.getByRole("button", { name: "Close" }).click();
      await expect(modal).toBeHidden();
      await expect(launcher).toBeFocused();
    }
    expect(
      posts.filter((post) => post.path === "/api/actions/confirm"),
    ).toEqual([]);
  });

  test("Setup Hub closes back to its launcher by Escape and Close", async ({
    page,
  }) => {
    await serveFleet(page, {
      "setup/state": {
        config_path: "/home/example/.config/keel/fleet.yaml",
        config_exists: true,
        config_digest: "digest-qa",
        rung: 2,
        hosts: [{ id: "studio", profile: "laptop", connection_kind: "local" }],
        tracing: { configured: false, export_from: [] },
      },
      tracing: { status: "unconfigured" },
      traces: { status: "unconfigured", traces: [] },
    });
    await page.goto("/#/tracing");
    const launcher = region(page, "Tracing")
      .getByRole("button", { name: "Set up tracing", exact: true })
      .first();
    for (const close of ["Escape", "Close"]) {
      await launcher.click();
      const hub = page.getByRole("dialog", { name: "Configure Keel Studio" });
      await expect(hub).toBeVisible();
      if (close === "Escape") await page.keyboard.press("Escape");
      else await hub.getByRole("button", { name: "Close" }).first().click();
      await expect(hub).toBeHidden();
      await expect(launcher).toBeFocused();
    }
  });

  test("accounts, tool versions and schedules show their own state", async ({
    page,
  }) => {
    await serveFleet(page);
    await page.goto("/#/machines");
    const machines = region(page, "Machines");
    await expect(machines.getByRole("status").first()).toContainText(
      "1 of 4 signed in · 2 need attention",
    );
    await expect(
      machines.getByRole("button", {
        name: "Fix sign-in for codex-default on studio",
      }),
    ).toBeVisible();
    await expect(machines.getByText("git: missing on builder")).toBeVisible();
    await expect(
      machines.getByText(
        /versions differ \(studio 0\.60\.0, builder 0\.58\.0\)/,
      ),
    ).toBeVisible();
    await expect(
      machines.getByRole("article", { name: "Scheduled jobs" }),
    ).toBeVisible();
  });

  test("Sync fleet previews before it runs and Close sends nothing", async ({
    page,
  }) => {
    const posts = recordPosts(page);
    await serveFleet(page);
    await page.goto("/#/machines");
    const launcher = region(page, "Machines").getByRole("button", {
      name: "Sync fleet",
    });
    for (const close of ["Escape", "Close"]) {
      await launcher.click();
      const sync = page.getByRole("dialog", { name: "Fleet sync" });
      await expect(sync).toContainText("Preview declared drift");
      await expect(
        sync.getByRole("button", { name: "Create dry-run plan" }),
      ).toBeVisible();
      if (close === "Escape") await page.keyboard.press("Escape");
      else await sync.getByRole("button", { name: "Close" }).click();
      await expect(sync).toBeHidden();
      await expect(launcher).toBeFocused();
    }
    expect(posts).toEqual([]);
  });
});

// ─── Network ─────────────────────────────────────────────────────────────

test.describe("Network", () => {
  test("direct, relayed, unmeasured and old samples read differently", async ({
    page,
  }) => {
    const old = sampled("builder", { direct: 0, relay: 2 });
    (old.data.latest as Json).timestamp = Math.floor(Date.now() / 1000) - 3600;
    await serveFleet(page, {
      shell: {
        ...(fullQa.shell as Json),
        hosts: ["studio", "builder", "edge", "spare"],
      },
      network: {
        hosts: [sampled("studio"), old, unsampled("edge"), unsampled("spare")],
      },
    });
    await page.goto("/#/network");
    const network = region(page, "Network");
    const card = (id: string) => network.getByRole("article", { name: id });
    await expect(card("studio")).toContainText("Healthy");
    await expect(card("studio")).toContainText("· Direct");
    await expect(card("builder")).toContainText("Out of date");
    await expect(card("builder")).toContainText("· Relayed only");
    for (const id of ["edge", "spare"])
      await expect(
        network.getByRole("heading", {
          name: `Network checks haven't run on ${id} yet`,
        }),
      ).toBeVisible();
    // The sampler is explained once for the page, not in every card.
    await expect(network.getByText(/cannot start the sampler/)).toHaveCount(1);
  });

  test("Check for new results re-reads only network evidence", async ({
    page,
  }) => {
    await serveFleet(page);
    await page.goto("/#/network");
    // A forced re-read carries ?refresh=1; only the network source may get one.
    const forced: string[] = [];
    page.on("request", (request) => {
      const url = new URL(request.url());
      if (url.searchParams.get("refresh") === "1") forced.push(url.pathname);
    });
    await region(page, "Network")
      .getByRole("button", { name: "Check for new results" })
      .click();
    await expect.poll(() => forced).toEqual(["/api/network"]);
  });
});

// ─── Security ────────────────────────────────────────────────────────────

test.describe("Security", () => {
  const posture = (extra: Json = {}) => ({
    ...(fullQa.security as Json),
    posture: {
      ...((fullQa.security as { posture: Json }).posture ?? {}),
      ...extra,
    },
  });

  for (const [name, security, expected] of [
    ["healthy", posture(), ["Clean", "All local hygiene checks clean."]],
    [
      "needs review",
      {
        ...posture({ grade: "warning", open_findings: 1, paths_leaked: 1 }),
        findings: [
          {
            severity: "medium",
            category: "paths",
            title: "Home path in a shared file",
            target: "./share.md",
            remediation: "Replace the path with a placeholder.",
          },
        ],
      },
      ["Needs review", "Home path in a shared file"],
    ],
    [
      "not scanned",
      posture({ grade: "", scanned_utc: "" }),
      ["Not scanned yet", "No findings yet. Run a security scan to check."],
    ],
    ["unsupported", null, ["Security scan unavailable on this server"]],
  ] as const)
    test(`${name} posture reads plainly from a read-only fixture`, async ({
      page,
    }) => {
      const posts = recordPosts(page);
      await serveFleet(page, {
        security: security as Json | null,
        "auth/session": { interactive: false, mode: "read_only" },
      });
      await page.goto("/#/security");
      const view = region(page, "Security");
      for (const text of expected) await expect(view).toContainText(text);
      if (name === "not scanned")
        await expect(view).not.toContainText("All local hygiene checks clean.");
      await expect(
        view.getByRole("button", { name: "Run security scan" }),
      ).toBeDisabled();
      expect(posts).toEqual([]);
    });
});

// ─── Cross-cutting ───────────────────────────────────────────────────────

test.describe("Every workspace at phone, zoomed and desktop widths", () => {
  for (const width of [320, 390, 1440])
    test(`no horizontal overflow and a reachable toolbar at ${width}px`, async ({
      page,
    }) => {
      const errors: string[] = [];
      page.on("pageerror", (error) => errors.push(error.message));
      await page.setViewportSize({ width, height: 800 });
      await serveFleet(page, ALERTS);
      for (const [route, label] of ROUTES) {
        await page.goto(`/#/${route}`);
        await expect(
          page.getByRole("navigation", { name: "Breadcrumb" }),
        ).toContainText(label);
        await expect(region(page, label)).toBeVisible();
        expect(await overflowX(page), route).toBeLessThanOrEqual(0);
        // Workers has its own Refresh, so stay inside the toolbar.
        const toolbar = page.locator(".topbar");
        for (const [name, control] of [
          ["Refresh", toolbar.locator("#refresh")],
          ["Alerts", toolbar.locator(".notify-badge")],
          ["Theme", toolbar.getByRole("combobox", { name: "Theme" })],
        ] as const)
          await expect(control, `${route} ${name}`).toBeInViewport({
            ratio: 1,
          });
      }
      expect(errors).toEqual([]);
    });

  test("400% zoom (320 CSS px) keeps primary controls whole", async ({
    page,
  }) => {
    // 1280×1024 at 400% zoom is a 320×256 CSS-pixel viewport.
    await page.setViewportSize({ width: 320, height: 256 });
    await serveFleet(page, ALERTS);
    for (const [route, label] of ROUTES) {
      await page.goto(`/#/${route}`);
      await expect(region(page, label)).toBeVisible();
      expect(await overflowX(page), route).toBeLessThanOrEqual(0);
      const clipped = await page.evaluate(() =>
        [...document.querySelectorAll("main button.primary, .topbar button")]
          .filter((el) => (el as HTMLElement).checkVisibility?.())
          .filter((el) => {
            const box = el.getBoundingClientRect();
            return box.left < -1 || box.right > innerWidth + 1;
          })
          .map((el) => el.textContent?.trim()),
      );
      expect(clipped, route).toEqual([]);
    }
  });

  test("the Factory stack stays readable at 320px", async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 800 });
    await serveFleet(page);
    await page.goto("/#/machines");
    const stack = region(page, "Machines").getByRole("article", {
      name: "Factory stack",
    });
    await stack.scrollIntoViewIfNeeded();
    const box = (await stack.boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(321);
    const small = await stack.evaluate((root) =>
      [...root.querySelectorAll("*")]
        .filter((el) => el.childNodes.length && el.textContent?.trim())
        .filter((el) => (el as HTMLElement).checkVisibility?.())
        .filter((el) => parseFloat(getComputedStyle(el).fontSize) < 12)
        .map((el) => el.textContent?.trim().slice(0, 20)),
    );
    expect(small).toEqual([]);
  });
});

test.describe("Navigation, focus and feedback", () => {
  test("browser Back and Forward step through workspaces", async ({ page }) => {
    await serveFleet(page);
    await page.goto("/#/overview");
    const rail = page.getByRole("complementary", { name: "Keel navigation" });
    await rail.getByRole("button", { name: "Projects" }).click();
    await expect(page).toHaveURL(/#\/projects$/);
    await rail.getByRole("button", { name: "Machines" }).click();
    await expect(page).toHaveURL(/#\/machines$/);
    await page.goBack();
    await expect(page).toHaveURL(/#\/projects$/);
    await expect(region(page, "Projects")).toBeVisible();
    await page.goForward();
    await expect(page).toHaveURL(/#\/machines$/);
    await expect(region(page, "Machines")).toBeVisible();
    await page.goBack();
    await page.goBack();
    await expect(page).toHaveURL(/#\/overview$/);
    await expect(region(page, "Overview")).toBeVisible();
  });

  for (const width of [390, 320])
    test(`the Recovery drawer closes on a ${width}px screen and returns focus`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 800 });
      await serveFleet(page, {
        status: hostReports({ builder: { swap_used_bytes: 6 * GIB } }),
      });
      await page.goto("/#/overview");
      const recover = region(page, "Overview")
        .getByRole("button", { name: /^builder\b/ })
        .getByRole("button", { name: "Review swap" });
      await recover.scrollIntoViewIfNeeded();
      await recover.click();
      await expect(drawer(page)).toHaveClass(/is-open/);
      const close = drawer(page).getByRole("button", { name: "Close" });
      await expect(close).toBeInViewport({ ratio: 1 });
      await close.click();
      await expect(drawer(page)).not.toHaveClass(/is-open/);
      await expect(recover).toBeFocused();
      expect(await overflowX(page)).toBeLessThanOrEqual(0);
    });

  test("Doctor shows a busy state and then its result", async ({ page }) => {
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => (release = resolve));
    // An offline machine keeps the walkthrough on step 2, where Doctor lives.
    await serveFleet(page, { status: hostReports({ builder: "ssh timeout" }) });
    await page.route("**/api/doctor**", async (route) => {
      await held;
      return route.fulfill({ status: 404, json: { error: "not found" } });
    });
    await page.addInitScript(() =>
      localStorage.setItem("keel.overview.setup", "show"),
    );
    await page.goto("/#/overview");
    const run = page.getByRole("button", { name: "Run doctor" });
    await run.click();
    await expect(run).toBeDisabled();
    await expect(run).toHaveAttribute("aria-busy", "true");
    const status = page.locator(".run-action-status").first();
    await expect(status).toHaveText("Checking…");
    release();
    await expect(run).toBeEnabled();
    await expect(status).toHaveText("Updated.");
  });

  for (const mode of ["light", "dark", "system"] as const)
    test(`${mode} theme keeps body text readable`, async ({ page }) => {
      if (mode !== "system") await setTheme(page, mode);
      else await page.emulateMedia({ colorScheme: "light" });
      await serveFleet(page);
      await page.goto("/#/overview");
      const expected = mode === "system" ? "light" : mode;
      await expect(page.locator("html")).toHaveAttribute(
        "data-theme",
        expected,
      );
      await expect(page.getByRole("combobox", { name: "Theme" })).toHaveValue(
        mode,
      );
      const overview = region(page, "Overview");
      for (const target of [
        overview.getByRole("heading", { level: 1 }),
        overview.locator(".ov-host strong").first(),
        page.getByRole("navigation", { name: "Breadcrumb" }).locator("b"),
      ])
        expect(await contrast(target)).toBeGreaterThanOrEqual(4.5);
    });

  test("reduced motion: no transitions, and feedback is words, not colour", async ({
    page,
  }) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    await serveFleet(page, {
      status: hostReports({ builder: { swap_used_bytes: 6 * GIB } }),
    });
    await page.goto("/#/overview");
    const builder = region(page, "Overview").getByRole("button", {
      name: /^builder\b/,
    });
    await expect(builder).toHaveCSS("transition-duration", "0s");
    // Each state is spelled out, so it never relies on colour or motion.
    await expect(builder).toContainText("Swap high");
    await expect(builder).toContainText("Relay");
  });
});
