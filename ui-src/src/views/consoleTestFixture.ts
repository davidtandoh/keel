// Shared Console fixture builder for view tests, so each suite does not repeat
// the full stub Console object (which the duplication gate flags as clones).
import { vi } from "vitest";
import type { Evidence } from "../console/model";
import type { Console } from "../console/store";

export interface ConsoleFixtureOptions {
  view?: string;
  evidence?: Partial<Evidence>;
  context?: Partial<Omit<Console, "e">>;
  /** Extra keys merged into `e` before `evidence`. */
  evidenceDefaults?: Record<string, unknown>;
  /** Include the optional setup-hub and trace openers (default true). */
  hubOpeners?: boolean;
}

export function makeConsoleFixture({
  view = "method",
  evidence = {},
  context = {},
  evidenceDefaults = {},
  hubOpeners = true,
}: ConsoleFixtureOptions = {}): Console {
  const value = {
    view,
    factory: "",
    pane: "skills",
    open: vi.fn(),
    close: vi.fn(),
    show: vi.fn(),
    showPane: vi.fn(),
    plan: vi.fn(),
    pin: vi.fn(),
    takeover: vi.fn(),
    refresh: vi.fn(),
    openPalette: vi.fn(),
    ...(hubOpeners ? { openSetupHub: vi.fn(), openTrace: vi.fn() } : {}),
    setFactory: vi.fn(),
    drawer: null,
    floor: null,
    revision: 0,
    connected: true,
    sessionsNote: "",
    unavailable: 0,
    stage: { current: null },
    theme: "dark",
    ...context,
    e: { factories: [], loops: [], ...evidenceDefaults, ...evidence },
  };
  return value as unknown as Console;
}
