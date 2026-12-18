import { describe, expect, it, vi } from "vitest";

// The stage engine reads the motion preference when it loads.
vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});
import { conduitIssues } from "./conduit";
import { conduitModel, type Api, type Evidence } from "./model";

const report = {
  healthy: false,
  topology: { primary_host: "node-1", engine: "mlflow", redactor_port: 5052 },
  harnesses: {
    claude: { present: false, aligned: false },
    codex: { present: true, aligned: false },
  },
  collector: { ready: { http_status: 404 }, health: { http_status: 404 } },
  tailscale_serve: { available: true, ingest_advertised: false },
  warnings: [
    "Claude settings.json is absent",
    "Codex OTLP settings differ from the manifest",
    "collector ready is unavailable",
    "collector health is unavailable",
    "Tailscale Serve services are not both advertised",
  ],
};
const parts = (tracing: Api, traces: Api = null) => {
  const { sources, hops, branches } = conduitModel({
    shell: { topology: { tracing: tracing.topology } },
    tracing,
    traces,
  } as unknown as Evidence);
  return Object.fromEntries(
    [...sources, ...hops, ...branches].map((part) => [part.id, part]),
  );
};

describe("conduitIssues", () => {
  it("files each warning once, under the part it is about", () => {
    const issues = conduitIssues(report);
    expect(Object.keys(issues).sort()).toEqual([
      "collector",
      "harness:codex",
      "manifold",
      "ui",
    ]);
    // Both collector probes describe one problem; codes stay in the tooltip.
    expect(issues.collector).toHaveLength(1);
    expect(issues.collector[0].raw).toContain("HTTP 404");
    expect(issues.collector[0].problem + issues.collector[0].fix).not.toContain(
      "404",
    );
  });

  it("keeps an unrecognised warning visible in the server's words", () => {
    const issues = conduitIssues({ warnings: ["Disk quota is nearly full"] });
    expect(issues.collector[0].problem).toBe("Disk quota is nearly full");
  });

  it("returns nothing without a report or warnings", () => {
    expect(conduitIssues(null)).toEqual({});
    expect(conduitIssues({ healthy: true })).toEqual({});
  });
});

describe("conduitModel health", () => {
  it("separates faults from optional parts that are not set up", () => {
    const part = parts(report);
    expect(part["harness:claude"]).toMatchObject({ tone: "", optional: true });
    expect(part["harness:codex"]).toMatchObject({
      sub: "Out of sync",
      tone: "warn",
      optional: false,
    });
    expect(part.collector).toMatchObject({ sub: "No response", tone: "bad" });
    expect(part.manifold).toMatchObject({ sub: "Not shared", tone: "warn" });
  });

  it("treats undeclared remote access as optional, with traces still flowing", () => {
    const part = parts({
      ...report,
      healthy: true,
      warnings: [],
      harnesses: { codex: { present: true, aligned: true } },
      collector: { ready: { http_status: 200 } },
    });
    expect(part.manifold).toMatchObject({ sub: "Not set up", optional: true });
    expect(part.collector).toMatchObject({ tone: "good", live: true });
    expect(part.store.live).toBe(true);
  });

  it("flags a responding part that still has a warning", () => {
    const part = parts({
      ...report,
      warnings: ["Disk quota is nearly full"],
      collector: { ready: { http_status: 200 } },
    });
    expect(part.collector).toMatchObject({ sub: "Has warnings", tone: "warn" });
  });

  it("does not alarm on a healthy backend that has no collector to probe", () => {
    const part = parts({
      topology: { engine: "local", primary_host: "node-1" },
      reader_status: "ok",
      healthy: true,
      warnings: [],
      harnesses: {},
      collector: { ready: { http_status: null } },
    });
    expect(part.collector).toMatchObject({
      title: "Trace reader",
      tone: "good",
    });
    expect(part.valve.tone).toBe("");
  });

  it("only calls the store healthy on evidence", () => {
    const tracing = { ...report, storage_diagnostics: { status: "remote" } };
    expect(parts(tracing).store.sub).toBe("Not checked");
    expect(parts(tracing, { status: "ok" }).store.sub).toBe("Healthy");
    expect(parts(tracing, { status: "auth_required" }).store.tone).toBe("warn");
  });
});
