import { describe, expect, it, vi } from "vitest";
// jsdom has no media queries; the motion clock reads one when it loads.
vi.hoisted(() => {
  window.matchMedia = () =>
    ({ matches: true, addEventListener() {} }) as unknown as MediaQueryList;
});
import { cronFirings } from "../format";
import {
  conveyorDiagram,
  governorDial,
  pipelineDiagram,
  stackDiagram,
} from "../stage/stageEngine";
import { componentNames, harnessName } from "../vocab";
import {
  catalogCoverage,
  dispatchState,
  driftCells,
  GOVERNOR_SPAWN_RULE,
  hardware,
  hostView,
  mapLinks,
  providerView,
  spawnWords,
  stackEntries,
  tracingState,
  type Evidence,
} from "./model";

describe("provider quota lanes", () => {
  it("keeps an unconfigured optional lane quiet", () => {
    const lane = providerView({ provider: "grok", status: "not_configured" });
    expect(lane.optional).toBe(true);
    expect(lane.tone).toBe("");
    expect(lane.locked).toBe(false);
    expect(lane.reading).toBe("Optional · not configured");
  });
  it("locks a lane that needs authentication", () => {
    const lane = providerView({ provider: "claude", status: "auth_required" });
    expect(lane.locked).toBe(true);
    expect(lane.optional).toBe(false);
  });
  it("clamps the remaining percentage into the gauge range", () => {
    expect(
      providerView({ provider: "codex", status: "ok", remaining_percent: 140 })
        .percent,
    ).toBe(100);
    expect(
      providerView({ provider: "codex", status: "low", remaining_percent: -5 })
        .level,
    ).toBe(0);
  });
  it("marks a low cached reading as a warning", () => {
    const lane = providerView({
      provider: "codex",
      status: "stale",
      remaining_percent: 12,
    });
    expect(lane.tone).toBe("warn");
    expect(lane.reading).toBe("12% · cached");
  });
});

describe("tool drift matrix", () => {
  const hosts = ["a", "b", "c"];
  it("flags the host that departs from the majority version", () => {
    const tool = {
      drift: true,
      hosts: {
        a: { present: true, version: "1.2" },
        b: { present: true, version: "1.2" },
        c: { present: true, version: "1.1" },
      },
    };
    expect(driftCells(tool, hosts)).toEqual(["present", "present", "drift"]);
  });
  it("marks every host as drifted when no version leads", () => {
    const tool = {
      drift: true,
      hosts: {
        a: { present: true, version: "1" },
        b: { present: true, version: "2" },
      },
    };
    expect(driftCells(tool, hosts)).toEqual(["drift", "drift", "offline"]);
  });
  it("separates a tool missing on one host from one absent everywhere", () => {
    expect(
      driftCells({ hosts: { a: { present: true }, b: { present: false } } }, [
        "a",
        "b",
      ]),
    ).toEqual(["present", "missing"]);
    expect(driftCells({ hosts: { a: { present: false } } }, ["a"])).toEqual([
      "absent",
    ]);
  });
});

describe("catalog coverage", () => {
  it("requires explicit evidence for each badge", () => {
    expect(catalogCoverage({ name: "estate-tools" })[0]).toBe("Unlinked");
    expect(catalogCoverage({ catalog: {} })[0]).toBe("Unlinked");
    expect(catalogCoverage({ catalog: { system: "ops" } })[0]).toBe(
      "catalog-info.yaml",
    );
    expect(
      catalogCoverage({
        catalog: { system: "ops" },
        catalog_source: "estate_override",
      })[0],
    ).toBe("Estate Override");
  });
});

describe("tracing valve", () => {
  it("reports each pipeline state in words", () => {
    expect(tracingState(null)[0]).toBe("Checking…");
    expect(tracingState({ status: "unconfigured" })[1]).toBe("pending");
    expect(tracingState({ status: "unavailable" })[1]).toBe("bad");
    expect(tracingState({ healthy: true })[0]).toBe("Healthy");
    expect(tracingState({ healthy: false, warnings: ["x"] })).toEqual([
      "Degraded",
      "warn",
      "1 warning",
    ]);
  });
});

describe("vocabulary", () => {
  it("names the worker UI adapter and the shared Gemini projection", () => {
    expect(componentNames.glass).toBe("Worker UI");
    expect(componentNames.session_backend).toBe("Session Manager");
    expect(harnessName("gemini")).toBe("Gemini / Antigravity");
    expect(harnessName("unknown-harness")).toBe("unknown-harness");
  });
});

describe("escapement schedule", () => {
  const start = Date.UTC(2026, 0, 5);
  it("counts hourly firings inside the window", () => {
    expect(cronFirings("0 * * * *", start, 24)).toHaveLength(24);
  });
  it("rejects a malformed expression", () => {
    expect(cronFirings("not a cron", start, 24)).toBeNull();
    expect(cronFirings("61 * * * *", start, 24)).toBeNull();
  });
});

describe("stage mechanisms", () => {
  it("draws the governor as an SVG node and accepts readings", () => {
    const dial = governorDial();
    expect(dial.root.namespaceURI).toBe("http://www.w3.org/2000/svg");
    dial.set(0.5, "good", true);
    dial.set(0, "pending", null);
    dial.destroy();
  });
  it("labels the worker UI tile in the exploded stack", () => {
    const stack = stackDiagram(() => {});
    stack.update([
      { slot: "glass", layer: "visibility", name: "omni", health: "healthy" },
    ] as never);
    expect(stack.root.textContent).toContain("Worker UI");
  });
  it("draws one wheel per pipeline stage and reports a pick", () => {
    const picked: string[] = [];
    const stages = ["spec", "build", "review"].map((id) => ({
      id,
      title: id,
      sub: "0 loops",
      tone: "",
      count: 0,
      active: false,
    }));
    const { root } = pipelineDiagram(stages, 1, (id) => picked.push(id));
    const wheels = root.querySelectorAll(".stage-wheel");
    expect(wheels).toHaveLength(3);
    wheels[1].dispatchEvent(new MouseEvent("click", { bubbles: true }));
    expect(picked).toEqual(["build"]);
  });
  it("lays out a conveyor for a single stage without dividing by zero", () => {
    const { root } = conveyorDiagram(
      [{ id: "Stop", title: "Stop", hooks: [], guards: 0 }] as never,
      () => {},
    );
    expect(new XMLSerializer().serializeToString(root)).not.toContain("NaN");
  });
});

describe("dispatch and governor wording", () => {
  const GIB = 1024 ** 3;
  const meta = {
    connection_kind: "local",
    profile: "laptop",
    resources: {
      min_free_disk_gb: 20,
      red_free_disk_gb: 10,
      max_ram_used_percent: 80,
      red_ram_used_percent: 90,
      max_swap_mb: 512,
      max_concurrent_workers: 2,
    },
  };
  const host = {
    id: "alpha",
    data: {
      metrics: {
        ram_used_bytes: 4 * GIB,
        ram_total_bytes: 16 * GIB,
        swap_used_bytes: 0,
        free_disk_bytes: 100 * GIB,
        load_1m: 1,
        cpu_cores: 8,
      },
    },
  };
  const evidence = (over: Partial<Evidence>): Evidence =>
    ({
      shell: {
        topology: {},
        adapters: [],
        schedules: [],
        hosts_meta: { alpha: meta },
        meta: { config_loaded: true, rung: 1 },
      },
      governor: { state: "GREEN", allow_background_spawns: true, reasons: [] },
      control: null,
      factories: [],
      loops: [],
      ...over,
    }) as Evidence;

  it("uses three-state dispatch status and treats missing or empty control as unknown", () => {
    for (const control of [
      null,
      undefined,
      "pending",
      {},
      { paused: false },
      { pause_dispatch: "yes" },
    ]) {
      expect(dispatchState(control)).toEqual({
        status: "unknown",
        known: false,
        paused: false,
        label: "Dispatch unknown",
      });
    }
    expect(dispatchState({ paused: false, block_new: false })).toEqual({
      status: "open",
      known: true,
      paused: false,
      label: "Dispatch open",
    });
    expect(dispatchState({ paused: true })).toEqual({
      status: "paused",
      known: true,
      paused: true,
      label: "Dispatch paused",
    });
    expect(dispatchState({ pause_dispatch: true }).status).toBe("paused");
    expect(dispatchState({ block_new: true }).label).toBe(
      "New dispatch blocked",
    );
  });

  it("reports Dispatch unknown on SSH links when control is missing or empty, and Dispatch open only when explicit", () => {
    const sshMeta = { ...meta, connection_kind: "ssh", profile: "station" };
    const sshHost = { ...host, id: "beta" };
    const unknownEv = evidence({
      shell: {
        topology: {},
        adapters: [],
        schedules: [],
        hosts_meta: { alpha: meta, beta: sshMeta },
        meta: { config_loaded: true, rung: 2 },
      },
      status: { hosts: [host, sshHost] },
      control: {},
    });
    const views = [
      hostView(unknownEv, host, meta),
      hostView(unknownEv, sshHost, sshMeta),
    ];
    expect(mapLinks(unknownEv, views)[0].tip).toContain("Dispatch unknown");
    expect(mapLinks(unknownEv, views)[0].tip).not.toContain("Dispatch open");

    const openEv = {
      ...unknownEv,
      control: { paused: false, block_new: false },
    };
    expect(mapLinks(openEv, views)[0].tip).toContain("Dispatch open");
  });

  it("uses backend governor state over local hardware thresholds so local host never contradicts governor", () => {
    const highSwapHost = {
      ...host,
      data: {
        metrics: { ...host.data.metrics, swap_used_bytes: 4 * GIB },
      },
    };
    const view = hostView(
      evidence({
        governor: {
          state: "GREEN",
          allow_background_spawns: true,
          reasons: [],
        },
      }),
      highSwapHost,
      meta,
    );
    expect(view.red).toBe(false);
    expect(view.workers.open).toBe(true);
    expect(view.tip).not.toContain("Admission held");
  });

  it("keeps cold swap OK without active pressure unless explicit ceiling or partition limit is exceeded", () => {
    const coldHost = {
      ...host,
      data: {
        metrics: {
          ...host.data.metrics,
          swap_used_bytes: 6.5 * GIB,
          active_memory_pressure: false,
        },
      },
    };
    const greenGov = {
      state: "GREEN",
      allow_background_spawns: true,
      soft_yellow_eligible: false,
    };
    const defaultSwapGauge = hardware(coldHost, meta, greenGov).find(
      (g) => g.key === "swap",
    );
    expect(defaultSwapGauge?.tone).toBe("good");
    expect(defaultSwapGauge?.word).toBe("OK");
    expect(defaultSwapGauge?.reference).toContain("Cold swap telemetry");
    const defaultView = hostView(
      evidence({ governor: greenGov }),
      coldHost,
      meta,
    );
    expect(defaultView.red).toBe(false);
    expect(defaultView.health).toBe("Online");
    expect(defaultView.tip).not.toContain("Swap RED");
    expect(defaultView.tip).not.toContain("Swap high");

    // Explicit opt-in cold_swap_ceiling_mb stays OK under ceiling and trips Swap RED above it.
    const coldMeta = {
      ...meta,
      swap_red_bytes: 3 * GIB,
      resources: {
        ...meta.resources,
        max_swap_mb: 1024,
        cold_swap_ceiling_mb: 4096,
      },
    };
    const underCeilingHost = {
      ...host,
      data: {
        metrics: {
          ...host.data.metrics,
          swap_used_bytes: 3.5 * GIB,
          active_memory_pressure: false,
        },
      },
    };
    const underGauge = hardware(underCeilingHost, coldMeta, greenGov).find(
      (g) => g.key === "swap",
    );
    expect(underGauge?.tone).toBe("good");
    expect(underGauge?.word).toBe("OK");

    const redGov = { state: "RED", allow_background_spawns: false };
    const overGauge = hardware(coldHost, coldMeta, redGov).find(
      (g) => g.key === "swap",
    );
    expect(overGauge?.tone).toBe("bad");
    expect(overGauge?.word).toBe("Swap RED");

    // Active OS memory pressure and Linux swap partition saturation still flag warn/bad.
    const pressureHost = {
      ...host,
      data: {
        metrics: {
          ...host.data.metrics,
          swap_used_bytes: 1.5 * GIB,
          active_memory_pressure: true,
        },
      },
    };
    const pressureGauge = hardware(pressureHost, meta, {
      state: "YELLOW",
      allow_background_spawns: false,
    }).find((g) => g.key === "swap");
    expect(pressureGauge?.tone).toBe("warn");
    expect(pressureGauge?.word).toBe("Pressure");

    const linuxPartitionHost = {
      ...host,
      data: {
        metrics: {
          ...host.data.metrics,
          swap_used_bytes: 9 * GIB,
          swap_total_bytes: 10 * GIB,
          active_memory_pressure: false,
        },
      },
    };
    const partitionGauge = hardware(linuxPartitionHost, meta, {
      state: "YELLOW",
      allow_background_spawns: false,
    }).find((g) => g.key === "swap");
    expect(partitionGauge?.tone).toBe("warn");
    expect(partitionGauge?.word).toBe("Swap high");
  });

  it("never reports Dispatch paused on a host until control says so", () => {
    for (const control of [null, undefined, { paused: false }]) {
      const view = hostView(evidence({ control }), host, meta);
      expect(view.tip.join(" ")).not.toMatch(
        /Dispatch paused|dispatch blocked/,
      );
      expect(view.outline).toBe("");
    }
    const paused = hostView(
      evidence({ control: { paused: true } }),
      host,
      meta,
    );
    expect(paused.tip).toContain("Dispatch paused");
    expect(paused.outline).toBe("warn");
  });

  it("calls governor RED held admission, not a dispatch pause", () => {
    const view = hostView(
      evidence({
        governor: { state: "RED", allow_background_spawns: false },
      }),
      host,
      meta,
    );
    expect(view.tip).toContain("Admission held");
    expect(view.tip).not.toContain("Dispatch paused");
  });

  it("describes YELLOW spawns from allow_background_spawns", () => {
    const governor = (allow: boolean) =>
      stackEntries(
        evidence({
          governor: {
            state: "YELLOW",
            allow_background_spawns: allow,
            recommended_worker_idle_timeout_s: 600,
          },
        }),
      ).find((entry) => entry.slot === "governor");
    const admitted = governor(true);
    expect(admitted?.safety_invariant).toBe(GOVERNOR_SPAWN_RULE);
    expect(admitted?.safety_invariant).not.toContain(
      "only when the local governor is GREEN",
    );
    expect(admitted?.detail).toContain(
      "Background spawns allowed under the Yellow worker cap",
    );
    expect(governor(false)?.detail).toContain(
      "Background spawns held at YELLOW",
    );
    expect(spawnWords({ state: "GREEN", allow_background_spawns: true })).toBe(
      "Background spawns allowed",
    );
    expect(spawnWords({ state: "RED", allow_background_spawns: false })).toBe(
      "Background spawns held",
    );
    expect(spawnWords(null)).toBe("");
  });
});
