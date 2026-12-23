import { expect, test } from "@playwright/test";
import { evidence, serve } from "./fixtures/wave2-e";

const GiB = 1024 ** 3;
const cases = [
  {
    name: "quiet",
    state: "GREEN",
    reason: undefined,
    admission: "Eligible; checked again before launch",
    pressure: false,
    observation: true,
    pressureText: "None detected",
    activityText: "No swap I/O observed over 1 second",
    action: "Review swap",
  },
  {
    name: "active",
    state: "YELLOW",
    reason: "active OS memory pressure",
    admission: "Held by current policy",
    pressure: true,
    observation: false,
    pressureText: "Active",
    activityText: "Swap I/O observed over 1 second",
    action: "Free up memory",
  },
  {
    name: "unknown",
    state: "YELLOW",
    reason: "OS memory pressure unavailable",
    admission: "Held by current policy",
    pressure: undefined,
    observation: undefined,
    pressureText: "Not measured",
    activityText: "Not measured",
    action: "Review swap",
  },
] as const;

for (const state of cases) {
  for (const width of [390, 1440]) {
    test(`Swap evidence remains distinct from admission: ${state.name}, ${width}px`, async ({
      page,
    }, testInfo) => {
      await page.setViewportSize({ width, height: 940 });
      const gov = {
        state: state.state,
        allow_background_spawns: state.state === "GREEN",
        reasons: state.reason ? [state.reason] : [],
        idle_swap_candidate: state.name === "quiet",
      };
      await serve(page, {
        shell: {
          ...evidence.shell,
          meta: { version: "0.1.1", config_loaded: true, rung: 3 },
          hosts: ["node-1"],
          hosts_meta: {
            "node-1": {
              connection_kind: "ssh",
              resources: {
                max_ram_used_percent: 85,
                red_ram_used_percent: 95,
                max_swap_mb: 1024,
                min_free_disk_gb: 20,
              },
            },
          },
          schedules: [],
        },
        status: {
          status: {
            hosts: [
              {
                id: "node-1",
                governor: gov,
                data: {
                  os: "Linux",
                  metrics: {
                    ram_total_bytes: 32 * GiB,
                    ram_used_bytes: 15 * GiB,
                    free_disk_bytes: 100 * GiB,
                    swap_used_bytes: 8 * GiB - 174 * 1024 ** 2,
                    swap_total_bytes: 8 * GiB,
                    active_memory_pressure: state.pressure,
                    swap_io_quiet: state.observation,
                    swap_attribution:
                      state.name === "active"
                        ? { cause: "active_pressure" }
                        : {},
                  },
                },
              },
            ],
          },
          governor: gov,
          tool_matrix: {},
        },
        housekeep: {
          hosts: [
            {
              host_id: "node-1",
              report: {
                pressure_cause: "unknown",
                estimated_reclaimable_bytes: 0,
                candidates: [],
              },
            },
          ],
        },
      });
      await page.goto("/");
      const control = page
        .locator(".ov-hosts")
        .getByRole("button", { name: state.action, exact: true });
      await expect(control).toBeVisible();
      await control.focus();
      await page.keyboard.press("Enter");
      const drawer = page.locator("#drawer");
      await expect(drawer).toBeVisible();
      for (const [label, value] of [
        ["Memory pressure", state.pressureText],
        ["Swap headroom", /174/],
        ["Recent swap activity", state.activityText],
        ["Background jobs", state.admission],
      ] as const) {
        const row = drawer.locator("dl.values > div").filter({
          has: page.locator("dt").filter({ hasText: new RegExp(`^${label}$`) }),
        });
        await expect(row.getByRole("definition")).toHaveText(value);
      }
      if (state.reason) await expect(drawer).toContainText(state.reason);
      await expect(
        drawer.getByText(
          "Swap is nearly full but idle. It does not hold background jobs.",
        ),
      ).toHaveCount(state.name === "quiet" ? 1 : 0);
      expect(
        await drawer.evaluate((el) => el.scrollWidth <= el.clientWidth),
      ).toBe(true);
      if (state.name === "quiet")
        await drawer.screenshot({
          path: testInfo.outputPath(`swap-quiet-${width}.png`),
          animations: "disabled",
        });
      await page.keyboard.press("Escape");
      await expect(drawer).not.toBeVisible();
    });
  }
}
