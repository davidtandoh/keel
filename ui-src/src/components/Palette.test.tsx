import { render, screen, cleanup } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, beforeAll, expect, it, vi } from "vitest";
import { Palette } from "./Palette";
// jsdom has no native dialog methods. Browser tests cover focus and dismissal.
beforeAll(() => {
  Object.defineProperty(HTMLDialogElement.prototype, "showModal", {
    configurable: true,
    value(this: HTMLDialogElement) {
      this.open = true;
    },
  });
});
afterAll(() =>
  Reflect.deleteProperty(HTMLDialogElement.prototype, "showModal"),
);
afterEach(cleanup);
it("filters with fuzzy search and selects with keyboard", async () => {
  const user = userEvent.setup();
  const run = vi.fn();
  const close = vi.fn();
  render(
    <Palette
      open
      onOpenChange={close}
      items={[
        { id: "host", label: "Node one", detail: "Host", run: vi.fn() },
        { id: "worker", label: "Worker one", detail: "Watch", run },
      ]}
    />,
  );
  await user.type(screen.getByRole("combobox"), "wko");
  expect(screen.getAllByRole("option")).toHaveLength(1);
  await user.keyboard("{Enter}");
  expect(run).toHaveBeenCalledOnce();
  expect(close).toHaveBeenCalledWith(false);
});
it("moves selection with arrow keys", async () => {
  const user = userEvent.setup();
  const second = vi.fn();
  const close = vi.fn();
  render(
    <Palette
      open
      onOpenChange={close}
      items={[
        { id: "a", label: "First", detail: "Host", run: vi.fn() },
        { id: "b", label: "Second", detail: "Worker", run: second },
      ]}
    />,
  );
  await user.click(screen.getByRole("combobox"));
  await user.keyboard("{ArrowDown}{Enter}");
  expect(second).toHaveBeenCalledOnce();
  expect(close).toHaveBeenCalledWith(false);
});
