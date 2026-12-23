import { afterAll, describe, expect, it, vi } from "vitest";
import { GIB, MIB } from "../format";
import {
  checksStep,
  fleetHeadline,
  fleetHeadlineFor,
  fleetSnapshot,
  floorVerdict,
  type Headline,
} from "./headline";
import type { Console } from "./store";

// The stage motion clock reads the reduced-motion query at module load.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
afterAll(() => vi.unstubAllGlobals());

const UNTRUTHFUL = /healthy|GREEN|\bdone\b/i;

describe("fleetHeadline", () => {
  it("is all clear only with complete, quiet evidence", () => {
    expect(fleetHeadline({ waiting: 0, config: true })).toMatchObject({
      state: "clear",
      title: "All clear",
      tone: "good",
    });
  });

  it("puts checking first, then missing setup", () => {
    expect(fleetHeadline({ checking: true, waiting: 3 }).state).toBe(
      "checking",
    );
    expect(fleetHeadline({ config: false, waiting: 3 })).toMatchObject({
      state: "setup",
      action: "Setup",
    });
  });

  it("counts things that need you, singular and plural", () => {
    expect(fleetHeadline({ waiting: 1, config: true })).toMatchObject({
      state: "needs-you",
      title: "Needs you · 1",
      short: "Needs you · 1",
      tone: "warn",
    });
    expect(fleetHeadline({ waiting: 2, urgent: 1 })).toMatchObject({
      title: "Needs you · 2",
      short: "Needs you · 2",
      tone: "bad",
    });
  });

  it("ranks open decisions above machines, quota and setup checks", () => {
    const all = {
      waiting: 2,
      attention: 1,
      lowQuota: ["Codex"],
      setupAttention: 1,
      incomplete: true,
    };
    expect(fleetHeadline(all).state).toBe("needs-you");
    expect(fleetHeadline({ ...all, waiting: 0 }).state).toBe("attention");
    expect(fleetHeadline({ ...all, waiting: 0, attention: 0 }).state).toBe(
      "quota",
    );
    expect(
      fleetHeadline({ ...all, waiting: 0, attention: 0, lowQuota: [] }).state,
    ).toBe("setup-incomplete");
    expect(
      fleetHeadline({
        ...all,
        waiting: 0,
        attention: 0,
        lowQuota: [],
        setupAttention: 0,
      }).state,
    ).toBe("incomplete");
  });

  it("marks critical machines and exhausted quota as bad", () => {
    expect(fleetHeadline({ waiting: 0, attention: 2, critical: true })).toEqual(
      {
        state: "attention",
        title: "2 machines need attention",
        short: "2 machines",
        tone: "bad",
        action: "View machine",
      },
    );
    expect(
      fleetHeadline({ waiting: 0, lowQuota: ["A", "B"], quotaOut: true }),
    ).toMatchObject({ title: "2 provider quotas are low", tone: "bad" });
  });

  it("never claims health unless the state is clear", () => {
    const inputs = [
      { checking: true, waiting: 0 },
      { config: false, waiting: 0 },
      { waiting: 4 },
      { waiting: 0, attention: 1 },
      { waiting: 0, lowQuota: ["Codex"] },
      { waiting: 0, setupAttention: 1 },
      { waiting: 0, incomplete: true },
    ];
    for (const input of inputs) {
      const headline = fleetHeadline(input);
      expect(headline.state).not.toBe("clear");
      expect(headline.tone).not.toBe("good");
      expect(`${headline.title} ${headline.short}`).not.toMatch(UNTRUTHFUL);
    }
  });
});

describe("checksStep", () => {
  const clear = fleetHeadline({ waiting: 0 });
  it("says the checks are done only when every row passed and all is clear", () => {
    for (const checks of [[], [{ tone: "good" }, { tone: "" }]])
      expect(checksStep(checks, clear)).toEqual({
        complete: true,
        note: "The checks are done.",
        status: "Complete",
      });
  });

  it("qualifies amber and red rows", () => {
    expect(checksStep([{ tone: "good" }, { tone: "warn" }], clear)).toEqual({
      complete: false,
      note: "Checks ran · 1 needs attention",
      status: "Needs attention",
    });
    expect(checksStep([{ tone: "bad" }, { tone: "warn" }], clear).note).toBe(
      "Checks ran · 2 need attention",
    );
  });

  it("never claims completion while a decision is open", () => {
    const step = checksStep([{ tone: "good" }], fleetHeadline({ waiting: 1 }));
    expect(step.complete).toBe(false);
    expect(step.note).toBe("Checks ran · Needs you · 1");
    expect(step.status).toBe("Needs attention");
  });
});

describe("floorVerdict", () => {
  const clear = fleetHeadline({ waiting: 0 });
  const waiting = fleetHeadline({ waiting: 2 });
  const attention = fleetHeadline({ waiting: 0, attention: 2 });
  it("keeps the machine verdict when the fleet is clear", () => {
    expect(floorVerdict(["This machine is healthy", "good"], clear)).toEqual([
      "This machine is healthy",
      "good",
    ]);
  });
  it("keeps the specific machine wording when both agree", () => {
    expect(
      floorVerdict(["2 of 2 machines need attention", "warn"], attention),
    ).toEqual(["2 of 2 machines need attention", "warn"]);
  });
  it("shows the shared headline whenever the two would disagree", () => {
    expect(floorVerdict(["This machine is healthy", "good"], waiting)).toEqual([
      "Needs you · 2",
      "warn",
    ]);
    expect(
      floorVerdict(["2 of 2 machines need attention", "warn"], clear),
    ).toEqual(["All clear", "good"]);
    expect(
      floorVerdict(["This machine needs attention", "warn"], waiting),
    ).toEqual(["Needs you · 2", "warn"]);
    const checking: Headline = fleetHeadline({ checking: true, waiting: 0 });
    expect(
      floorVerdict(["All 2 machines are healthy", "good"], checking),
    ).toEqual(["Checking your machines…", ""]);
  });
});

describe("fleetSnapshot", () => {
  const host = {
    connection_kind: "local",
    resources: {
      min_free_disk_gb: 20,
      red_free_disk_gb: 10,
      max_ram_used_percent: 80,
      red_ram_used_percent: 90,
      max_swap_mb: 512,
    },
  };
  const metrics = {
    ram_used_bytes: 12 * GIB,
    ram_total_bytes: 36 * GIB,
    swap_used_bytes: 10 * MIB,
    free_disk_bytes: 94 * GIB,
  };
  const evidence = {
    shell: { meta: { config_loaded: true }, hosts_meta: { alpha: host } },
    status: { hosts: [{ id: "alpha", data: { metrics } }] },
    governor: { state: "GREEN", reasons: [] },
    workers: { workers: [] },
    decisions: { items: [] as unknown[] },
    toolMatrix: { codex: { hosts: { alpha: { present: true } } } },
    control: { paused: false, block_new: false },
  };
  const consoleWith = (e: Record<string, unknown>) =>
    ({ e, factory: "", unavailable: 0 }) as unknown as Console;

  it("is all clear for a quiet, fully measured machine", () => {
    const snapshot = fleetSnapshot(consoleWith(evidence));
    expect(snapshot.checks.map((check) => check.tone)).toEqual([
      "good",
      "good",
      "good",
      "good",
      "good",
    ]);
    expect(snapshot.headline.state).toBe("clear");
  });

  it("counts open decisions even while the governor reads GREEN", () => {
    const decision = { source: "keel_job", severity: "warning", title: "Job" };
    const headline = fleetHeadlineFor(
      consoleWith({ ...evidence, decisions: { items: [decision, decision] } }),
    );
    expect(headline.title).toBe("Needs you · 2");
    expect(headline.title).not.toMatch(UNTRUTHFUL);
  });

  it("reports setup incomplete when an agent check is amber", () => {
    const snapshot = fleetSnapshot(
      consoleWith({
        ...evidence,
        toolMatrix: { codex: { hosts: { alpha: { present: false } } } },
      }),
    );
    expect(snapshot.checks.at(-1)).toEqual({
      label: "Agents",
      tone: "warn",
      word: "None installed",
    });
    expect(snapshot.headline.title).toBe("Setup incomplete");
    expect(checksStep(snapshot.checks, snapshot.headline).note).toBe(
      "Checks ran · 1 needs attention",
    );
  });

  const withMetrics = (over: Record<string, unknown>, more = {}) =>
    consoleWith({
      ...evidence,
      status: {
        hosts: [{ id: "alpha", data: { metrics: { ...metrics, ...over } } }],
      },
      ...more,
    });

  it("keeps a GREEN machine with high swap all clear and setup step 2 complete", () => {
    const snapshot = fleetSnapshot(withMetrics({ swap_used_bytes: 4 * GIB }));
    // The advisory reading stays visible on the gauge and the check row.
    expect(
      snapshot.machines[0].gauges.find((g) => g.key === "swap"),
    ).toMatchObject({ tone: "warn", word: "Swap high", diagnostic: true });
    expect(snapshot.checks.find((check) => check.label === "Swap")).toEqual({
      label: "Swap",
      tone: "",
      word: "Swap high",
    });
    expect(snapshot.pressure).toEqual([]);
    expect(snapshot.flaggedHosts.size).toBe(0);
    expect(snapshot.headline.title).toBe("All clear");
    expect(checksStep(snapshot.checks, snapshot.headline)).toEqual({
      complete: true,
      note: "The checks are done.",
      status: "Complete",
    });
  });

  it("does not derive YELLOW from high swap on a machine without a governor", () => {
    const snapshot = fleetSnapshot(
      withMetrics({ swap_used_bytes: 4 * GIB }, { governor: null }),
    );
    expect(snapshot.machines[0].state).toBe("GREEN");
    expect(snapshot.flaggedHosts.size).toBe(0);
  });

  it.each([
    ["high RAM", { ram_used_bytes: 30 * GIB }, "RAM"],
    ["low disk", { free_disk_bytes: 15 * GIB }, "Disk"],
  ])(
    "still escalates a GREEN machine under %s, with or without high swap",
    (_name, pressure, label) => {
      for (const swap of [10 * MIB, 4 * GIB]) {
        const snapshot = fleetSnapshot(
          withMetrics({ ...pressure, swap_used_bytes: swap }),
        );
        expect(snapshot.flaggedHosts.has("alpha")).toBe(true);
        expect(snapshot.headline.title).toBe("1 machine needs attention");
        expect(
          snapshot.checks.find((check) => check.label === label),
        ).toMatchObject({ tone: "warn", word: "Caution" });
        expect(checksStep(snapshot.checks, snapshot.headline)).toMatchObject({
          complete: false,
          note: "Checks ran · 1 needs attention",
        });
      }
    },
  );

  it("counts host sign-in issues as machine attention", () => {
    const snapshot = fleetSnapshot(
      consoleWith({
        ...evidence,
        accounts: {
          profiles: [
            { host: "alpha", auth_state: "sign_in_required", label: "Claude" },
          ],
        },
      }),
    );
    expect(snapshot.flaggedHosts.has("alpha")).toBe(true);
    expect(snapshot.headline.title).toBe("1 machine needs attention");
  });

  it("scopes waiting counts to the selected factory", () => {
    const proposal = {
      source: "keel_job",
      severity: "warning",
      title: "Job",
      factory: "b",
    };
    const snapshot = fleetSnapshot({
      ...consoleWith({ ...evidence, decisions: { items: [proposal] } }),
      factory: "a",
    } as unknown as Console);
    expect(snapshot.waiting).toBe(0);
  });

  it("is incomplete, not clear, when the decision queue is missing", () => {
    const { decisions: _decisions, ...rest } = evidence;
    expect(fleetHeadlineFor(consoleWith(rest)).state).toBe("incomplete");
  });
});
