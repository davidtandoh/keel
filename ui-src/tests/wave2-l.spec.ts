import { expect, test } from "@playwright/test";
import { healthyTracing, serveTracing } from "./fixtures/tracing";

for (const [part, address] of [
  ["Remote access", healthyTracing.topology.ingest_url],
  ["Trace viewer", healthyTracing.topology.ui_url],
]) {
  test(`${part} keeps the address together and groups both commands`, async ({
    page,
  }) => {
    await serveTracing(page);
    await page.goto("/#/tracing");
    await page
      .getByRole("group", { name: "Trace pipeline" })
      .getByRole("button", { name: new RegExp(`^${part}`) })
      .click();
    const drawer = page.locator("#drawer");
    const url = drawer.getByText(address, { exact: true });
    await expect(url).toBeVisible();
    expect(
      await url.evaluate((element) => {
        const range = document.createRange();
        range.selectNodeContents(element);
        return range.getClientRects().length;
      }),
    ).toBe(1);
    await expect(drawer.locator("summary")).toHaveText(["Show commands"]);
    await expect(drawer.locator("code:visible")).toHaveCount(0);
    await drawer.getByText("Show commands").click();
    await expect(drawer.locator("code:visible")).toHaveText([
      "keel tracing status --config fleet.yaml",
      "keel tracing canary --config fleet.yaml",
    ]);
  });
}
