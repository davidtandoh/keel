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
  driftCells,
  providerView,
  tracingState,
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
