// Spec 42: offline brand marks and domain icons on every workspace, in both
// themes. Nothing is fetched, nothing is blank and nothing covers text.
import { expect, test, type Page } from "@playwright/test";
import { floorEvidence, serveFloor } from "./fixtures/floor";
import { serveTracing } from "./fixtures/tracing";
import { evidence, serve } from "./fixtures/wave2-e";

type Json = Record<string, unknown>;

const status = evidence.status as { status: Json };
const worker = (pid: number, host: string, harness: string): Json => ({
  id: `w${pid}`,
  pid,
  host,
  harness,
  surface: "rex",
  title: `Sample ${harness} task`,
  state: "running",
  native_session_id: `w${pid}-session`,
});
const overrides: Record<string, Json> = {
  status: {
    ...status,
    status: {
      hosts: (status.status.hosts as { id: string; data: Json }[]).map(
        (host) => ({
          ...host,
          data: {
            ...host.data,
            os: host.id === "studio" ? "Darwin" : "Linux",
          },
        }),
      ),
    },
  },
  workers: {
    workers: [
      worker(101, "studio", "claude"),
      worker(102, "builder", "codex"),
      worker(103, "builder", "future-agent"),
    ],
  },
  quota: {
    status: "ready",
    providers: ["claude", "codex"].map((provider) => ({
      provider,
      status: "ok",
      remaining_percent: 64,
    })),
  },
  decisions: {
    items: [
      {
        id: "d1",
        kind: "account",
        severity: "urgent",
        title: "Codex needs sign in on studio",
        detail: "Sign in to continue.",
        source: "accounts",
        host: "studio",
        action_id: "account.guided_auth",
        action_params: { host: "studio", provider: "codex" },
      },
    ],
    generated_utc: "2026-12-17T12:00:00Z",
  },
  method: {
    instructions: [
      { harness: "claude", template: "CLAUDE.md", present: true, lines: 88 },
      { harness: "kiro", template: "AGENTS.md", present: true, lines: 92 },
    ],
    skills: [
      {
        name: "review",
        description: "Review a change",
        harnesses: ["claude", "codex"],
      },
    ],
  },
  security: {
    summary: { grade: "clean", open_findings: 0 },
    watchdog: { installed: true, platform: "launchd", interval_seconds: 900 },
    sensors: [],
    findings: [],
  },
};

const THEMES = {
  dark: "rgb(16, 18, 15)",
  light: "rgb(245, 245, 244)",
} as const;
type Theme = keyof typeof THEMES;

const WORKSPACES: {
  view: string;
  marks: string[];
  icons: string[];
  /** A button to press first, for marks one step in. */
  press?: string;
}[] = [
  { view: "overview", marks: ["claude", "macos"], icons: ["ram"] },
  { view: "workers", marks: ["claude", "codex", "monogram"], icons: [] },
  { view: "flows", marks: ["claude", "codex", "mlflow"], icons: [] },
  { view: "decisions", marks: ["codex", "macos"], icons: ["lock"] },
  { view: "method", marks: ["coordinator"], icons: ["l1", "experiment"] },
  {
    view: "method",
    press: "Memory",
    marks: ["claude", "codex", "kiro"],
    icons: ["l0", "l1", "l2"],
  },
  { view: "projects", marks: ["monogram"], icons: ["repo", "hub", "catalog"] },
  {
    view: "projects",
    press: "Details",
    marks: ["monogram"],
    icons: ["branch", "hub"],
  },
  { view: "machines", marks: ["macos", "linux", "rex"], icons: ["disk"] },
  { view: "security", marks: ["macos"], icons: ["shield", "watchdog"] },
  { view: "floor", marks: ["linux", "claude", "codex"], icons: [] },
];

async function open(page: Page, view: string, theme: Theme) {
  await page.addInitScript(
    (value) => localStorage.setItem("keel.theme", value),
    theme,
  );
  if (view === "flows") await serveTracing(page);
  else if (view === "floor")
    await serveFloor(page, {
      ...floorEvidence(),
      workers: {
        workers: [
          worker(201, "station", "claude"),
          worker(202, "builder-1", "codex"),
        ],
      },
    });
  else await serve(page, overrides);
  await page.goto(`/#/${view}`);
  // Every workspace stays mounted, so prove the asked-for one is on screen.
  await expect(page.locator(`main section#${view}`)).toBeVisible();
}

/** Icons that are blank, or that sit on top of nearby text. */
const faults = (page: Page) =>
  page.evaluate(() => {
    const found: string[] = [];
    const icons = [
      ...document.querySelectorAll<SVGElement>(
        "main svg.brand-mark, main svg.domain-icon",
      ),
    ].filter((icon) => icon.checkVisibility());
    for (const icon of icons) {
      const name = icon.dataset.brand ?? icon.dataset.icon;
      const box = icon.getBoundingClientRect();
      if (box.width < 12 || box.height < 12)
        found.push(`${name} is ${box.width}x${box.height}`);
      const scope =
        icon.closest("tr, li, article, header, .sheet") ?? icon.parentElement!;
      const walker = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        if (!node.textContent?.trim() || icon.contains(node)) continue;
        // Visually hidden text has no ink to cover.
        if (node.parentElement?.closest(".visually-hidden, .sr-only")) continue;
        const range = document.createRange();
        range.selectNodeContents(node);
        for (const text of range.getClientRects()) {
          const x =
            Math.min(box.right, text.right) - Math.max(box.left, text.left);
          const y =
            Math.min(box.bottom, text.bottom) - Math.max(box.top, text.top);
          if (text.width > 1 && x > 1 && y > 1)
            found.push(`${name} covers "${node.textContent.trim()}"`);
        }
      }
    }
    for (const image of document.images)
      if (!image.complete || !image.naturalWidth)
        found.push(`broken image ${image.src}`);
    return found;
  });

for (const theme of Object.keys(THEMES) as Theme[])
  for (const { view, marks, icons, press } of WORKSPACES)
    test(`${view}${press ? ` › ${press}` : ""} shows its marks in ${theme}`, async ({
      page,
      baseURL,
    }) => {
      const requests: string[] = [];
      page.on("request", (request) => requests.push(request.url()));
      await open(page, view, theme);
      await expect(page.locator("html")).toHaveCSS(
        "background-color",
        THEMES[theme],
      );
      if (press)
        await page
          .locator(`#${view}`)
          .getByRole("button", { name: press })
          .first()
          .click();
      for (const id of marks)
        await expect(
          page.locator(`main svg[data-brand="${id}"]:visible`).first(),
        ).toBeVisible();
      for (const name of icons)
        await expect(
          page.locator(`main svg[data-icon="${name}"]:visible`).first(),
        ).toBeVisible();
      expect(await faults(page)).toEqual([]);

      // The marks add no requests: same origin only, and no image of any kind
      // beyond the app's own manifest icon.
      const origin = new URL(baseURL!).origin;
      expect(requests.filter((url) => new URL(url).origin !== origin)).toEqual(
        [],
      );
      expect(
        requests.filter((url) =>
          /\.(svg|png|jpe?g|gif|webp|ico|woff2?)(\?|$)/.test(
            url.replace(/\/icon-\d+\.png$/, "/"),
          ),
        ),
      ).toEqual([]);
    });

test("a mark takes its colour from the theme", async ({ page }) => {
  await open(page, "machines", "dark");
  const mark = page.locator('main svg[data-brand="macos"]:visible').first();
  const ink = () => mark.evaluate((node) => getComputedStyle(node).color);
  await expect(mark).toBeVisible();
  const dark = await ink();
  const light = await page.context().newPage();
  await open(light, "machines", "light");
  const other = light.locator('main svg[data-brand="macos"]:visible').first();
  await expect(other).toBeVisible();
  expect(await other.evaluate((node) => getComputedStyle(node).color)).not.toBe(
    dark,
  );
});

test("a project title stays level with the reason below it", async ({
  page,
}) => {
  await open(page, "projects", "dark");
  const card = page.locator(".proj").first();
  const left = async (selector: string) =>
    (await card.locator(selector).boundingBox())!.x;
  expect(
    Math.abs((await left(".proj-name")) - (await left(".proj-reason"))),
  ).toBeLessThanOrEqual(2);
});

test("a project shows worktree, catalog and evaluation icons in its details", async ({
  page,
}) => {
  await open(page, "projects", "dark");
  const card = page.locator(".proj", { hasText: "payments-api" });
  await card.getByRole("button", { name: "Details" }).click();
  await expect(card.locator('svg[data-icon="worktree"]')).toBeVisible();
  await card.getByRole("button", { name: "payments-api", exact: true }).click();
  const drawer = page.locator("#drawer");
  for (const name of ["catalog", "eval", "worker"])
    await expect(
      drawer.locator(`svg[data-icon="${name}"]`).first(),
    ).toBeVisible();
});

test("a decision marks its machines, agent and next step", async ({ page }) => {
  await open(page, "decisions", "light");
  const queue = page.locator("#decisions");
  // P2-2: the source and machines are quiet text with their marks.
  await expect(
    queue
      .locator(".decision-source-part", { hasText: "Target" })
      .locator("svg"),
  ).toHaveAttribute("data-brand", "macos");
  await expect(
    queue.locator(".pill", { hasText: "Urgent" }).locator("svg"),
  ).toHaveAttribute("data-icon", "alert");
  await expect(
    queue.getByRole("list", { name: "In this queue" }),
  ).toContainText("Sign in");
});

for (const width of [1440, 390])
  for (const view of ["overview", "projects", "machines", "floor"])
    test(`${view} marks fit the page at ${width}px`, async ({ page }) => {
      await page.setViewportSize({ width, height: 900 });
      await open(page, view, "dark");
      await expect(
        page.locator("main svg.brand-mark:visible").first(),
      ).toBeVisible();
      const overflow = () =>
        page.evaluate(
          () =>
            document.documentElement.scrollWidth -
            document.documentElement.clientWidth,
        );
      expect(await overflow()).toBeLessThanOrEqual(0);
      expect(await faults(page)).toEqual([]);
    });
