import { render, screen, cleanup } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, beforeAll, expect, it, vi } from "vitest";
import { VIEWS } from "../console/store";
import { Palette, workspaceItems } from "./Palette";
// The stage motion clock reads the reduced-motion query at module load.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
// jsdom has no native dialog methods. Browser tests cover focus and dismissal.
beforeAll(() => {
  Object.defineProperty(HTMLDialogElement.prototype, "showModal", {
    configurable: true,
    value(this: HTMLDialogElement) {
      this.open = true;
    },
  });
});
afterAll(() => {
  Reflect.deleteProperty(HTMLDialogElement.prototype, "showModal");
  vi.unstubAllGlobals();
});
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
it("lists each workspace once, keyed by view id", () => {
  const show = vi.fn();
  const items = workspaceItems(show);
  const ids = items.map((item) => item.id);
  expect(new Set(ids).size).toBe(ids.length);
  expect(ids).toEqual(VIEWS.map(([id]) => `view-${id}`));
  expect(items.filter((item) => item.label === "Method")).toHaveLength(1);
  items.find((item) => item.label === "Method")?.run();
  expect(show).toHaveBeenCalledWith("method");
});
it("never renders a duplicate entry, even when callers pass one", async () => {
  const user = userEvent.setup();
  const items = workspaceItems(vi.fn());
  const method = items.find((item) => item.id === "view-method")!;
  render(
    <Palette
      open
      onOpenChange={vi.fn()}
      items={[...items, { ...method, detail: "Workspace · key 3" }]}
    />,
  );
  await user.type(screen.getByRole("combobox"), "Method");
  const options = screen
    .getAllByRole("option")
    .filter((option) => option.textContent?.startsWith("Method"));
  expect(options).toHaveLength(1);
  expect(options[0].textContent).toContain("key 7");
});
