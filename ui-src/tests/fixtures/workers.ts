// Worker detail helpers. A row opens the worker in the detail pane; pinning
// is an explicit toggle there, and the dock shows again once it closes.
import { expect, type Locator, type Page } from "@playwright/test";

export const workerDetail = (page: Page) =>
  page.getByRole("region", { name: "Worker detail" });

/** Open a worker from its row, pin it to the dock, then close the detail. */
export async function pinFromRow(page: Page, row: Locator) {
  await row.locator(".worker-summary").click();
  const detail = workerDetail(page);
  const pin = detail.getByRole("button", { name: /^Pin/ });
  if ((await pin.getAttribute("aria-pressed")) !== "true") await pin.click();
  await expect(pin).toHaveAttribute("aria-pressed", "true");
  await detail.getByRole("button", { name: "Close worker detail" }).click();
  await expect(detail).toHaveCount(0);
}
