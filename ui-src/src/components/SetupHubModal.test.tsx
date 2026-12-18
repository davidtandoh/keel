import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, describe, expect, it, vi } from "vitest";

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {} }));
});

import * as api from "../api";
import { SetupHubModal } from "./SetupHubModal";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllGlobals());

const setupState = {
  config_path: "/tmp/fleet.yaml",
  config_exists: false,
  config_digest: "abc123",
  rung: 1,
  hosts: [
    { id: "local", profile: "laptop", connection_kind: "local" },
    { id: "station", profile: "station", connection_kind: "ssh" },
  ],
  tracing: {
    configured: false,
    primary_host: null,
    engine: null,
    endpoint: null,
    export_from: [],
    experiment_id: null,
    availability: {
      collectors_on_path: ["otelcol"],
      harness_hints: [
        {
          agent: "claude",
          config_present: true,
          config_path: "~/.claude/settings.json",
          configured: false,
        },
        {
          agent: "antigravity",
          config_present: true,
          config_path: "~/.gemini/settings.json",
          configured: false,
        },
      ],
      default_loopback_endpoint: "http://127.0.0.1:4318",
    },
  },
  schedules: {
    count: 0,
    presets_configured: [],
    items: [],
  },
  method: {
    configured: false,
    kit_root: null,
    skill_roots: [],
    traces_path: null,
    playbooks_path: null,
    detected_kits: [
      {
        path: "~/workspace/starter-kit",
        label: "starter-kit",
        has_core_md: true,
        has_skills_dir: true,
        skill_count: 14,
      },
    ],
  },
};

describe("SetupHubModal", () => {
  it("loads setup state and plans + confirms across Tracing, Schedules, and Method Kit tabs", async () => {
    const user = userEvent.setup();
    const onApplied = vi.fn();
    vi.spyOn(api, "getJson").mockResolvedValue(setupState);
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValueOnce({
        plan_id: "plan-trace",
        action_id: "setup.tracing",
        summary: "Configure OTLP tracing on local",
        command_preview: "keel tracing setup --primary local --apply",
        affected_paths: ["/tmp/fleet.yaml"],
        expires_utc: "2026-12-16T00:00:00Z",
        preview: {
          rendered_yaml: "topology:\n  tracing:\n    primary_host: local\n",
          agent_previews: [
            {
              agent: "antigravity",
              config_path: "~/.gemini/settings.json",
              snippet: '{"otel":true}',
            },
          ],
        },
      })
      .mockResolvedValueOnce({
        status: "succeeded",
        summary: "Tracing configured",
        output_preview: "Updated fleet.yaml",
      })
      .mockResolvedValueOnce({
        plan_id: "plan-sched",
        action_id: "setup.schedules",
        summary: "Configure 2 maintenance schedules",
        command_preview: "keel schedule sync --apply",
        affected_paths: ["/tmp/fleet.yaml"],
        expires_utc: "2026-12-16T00:00:00Z",
        preview: {
          rendered_yaml: "schedules:\n  - id: hygiene-cleanup\n",
          schedule_previews: [
            {
              id: "hygiene-cleanup",
              host: "local",
              kind: "inspect-clean",
              cron: "0 4 * * 0",
              recommended_platform: "launchd",
              launchd_plist: "<plist/>",
              systemd_service: "",
              systemd_timer: "",
            },
          ],
        },
      })
      .mockResolvedValueOnce({
        plan_id: "plan-method",
        action_id: "setup.method_root",
        summary: "Configure Method kit root",
        command_preview: "keel method root --apply",
        affected_paths: ["/tmp/fleet.yaml"],
        expires_utc: "2026-12-16T00:00:00Z",
        preview: {
          rendered_yaml: "method:\n  kit_root: ~/workspace/starter-kit\n",
        },
      });

    render(
      <SetupHubModal
        open
        initialTab="tracing"
        onOpenChange={vi.fn()}
        interactive
        onApplied={onApplied}
      />,
    );

    const dialog = within(
      await screen.findByRole("dialog", { name: "Configure Keel Studio" }),
    );
    expect(dialog.getByText("Tracing unconfigured")).toBeTruthy();

    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    expect(
      await dialog.findByText(/Configure OTLP tracing on local/),
    ).toBeTruthy();
    expect(dialog.getByText(/Per-agent hook previews/)).toBeTruthy();

    await user.click(dialog.getByRole("button", { name: "Confirm & Apply" }));
    expect(await dialog.findByText("Tracing configured")).toBeTruthy();
    expect(onApplied).toHaveBeenCalledTimes(1);

    await user.click(dialog.getByRole("tab", { name: "Retro & Schedules" }));
    await user.click(
      dialog.getByRole("button", { name: "Preview Schedules Plan" }),
    );
    expect(
      await dialog.findByText(/Configure 2 maintenance schedules/),
    ).toBeTruthy();
    expect(dialog.getByText(/launchd \/ systemd unit previews/)).toBeTruthy();

    await user.click(dialog.getByRole("tab", { name: "Method Kit & Skills" }));
    await user.click(
      dialog.getByRole("button", { name: /starter-kit · 14 skills/ }),
    );
    await user.click(
      dialog.getByRole("button", { name: "Preview Method Plan" }),
    );
    expect(await dialog.findByText(/Configure Method kit root/)).toBeTruthy();

    expect(post).toHaveBeenNthCalledWith(
      1,
      "/api/actions/plan",
      expect.objectContaining({
        action_id: "setup.tracing",
        params: expect.objectContaining({
          primary_host: "local",
          enabled_agents: ["claude", "antigravity"],
        }),
      }),
    );
    expect(post).toHaveBeenNthCalledWith(4, "/api/actions/plan", {
      action_id: "setup.method_root",
      params: {
        kit_root: "~/workspace/starter-kit",
        skill_roots: ["~/workspace/starter-kit/skills"],
      },
    });
  });

  it("clears active plan and Confirm button whenever any form field is edited", async () => {
    const user = userEvent.setup();
    vi.spyOn(api, "getJson").mockResolvedValue(setupState);
    const post = vi
      .spyOn(api, "postJson")
      .mockResolvedValueOnce({
        plan_id: "plan-stale",
        action_id: "setup.tracing",
        summary: "Configure OTLP tracing on local",
        command_preview: "keel tracing setup --primary local --apply",
        affected_paths: ["/tmp/fleet.yaml"],
        expires_utc: "2026-12-16T00:00:00Z",
      })
      .mockResolvedValueOnce({
        plan_id: "plan-fresh",
        action_id: "setup.tracing",
        summary: "Configure OTLP tracing on local (updated)",
        command_preview:
          "keel tracing setup --primary local --experiment exp-2 --apply",
        affected_paths: ["/tmp/fleet.yaml"],
        expires_utc: "2026-12-16T00:00:00Z",
      })
      .mockResolvedValueOnce({
        plan_id: "plan-method-stale",
        action_id: "setup.method_root",
        summary: "Configure Method kit root",
        command_preview: "keel method root --apply",
        affected_paths: ["/tmp/fleet.yaml"],
        expires_utc: "2026-12-16T00:00:00Z",
      });

    render(
      <SetupHubModal
        open
        initialTab="tracing"
        onOpenChange={vi.fn()}
        interactive
        onApplied={vi.fn()}
      />,
    );

    const dialog = within(
      await screen.findByRole("dialog", { name: "Configure Keel Studio" }),
    );
    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    expect(
      dialog.getByRole("button", { name: "Confirm & Apply" }),
    ).toBeTruthy();

    await user.type(dialog.getByLabelText("Experiment ID (optional)"), "exp-2");
    expect(
      dialog.queryByRole("button", { name: "Confirm & Apply" }),
    ).toBeNull();
    expect(
      dialog.queryByRole("region", { name: "Setup plan preview" }),
    ).toBeNull();

    await user.click(
      dialog.getByRole("button", { name: "Preview Tracing Plan" }),
    );
    expect(
      await dialog.findByText(/Configure OTLP tracing on local \(updated\)/),
    ).toBeTruthy();
    expect(post).toHaveBeenNthCalledWith(
      2,
      "/api/actions/plan",
      expect.objectContaining({
        action_id: "setup.tracing",
        params: expect.objectContaining({ experiment_id: "exp-2" }),
      }),
    );

    await user.click(dialog.getByRole("tab", { name: "Method Kit & Skills" }));
    await user.click(
      dialog.getByRole("button", { name: "Preview Method Plan" }),
    );
    expect(
      dialog.getByRole("button", { name: "Confirm & Apply" }),
    ).toBeTruthy();
    await user.type(
      dialog.getByLabelText("Method kit root (optional)"),
      "~/workspace/other-kit",
    );
    expect(
      dialog.queryByRole("button", { name: "Confirm & Apply" }),
    ).toBeNull();
  });
});
