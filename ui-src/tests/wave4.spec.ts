import { expect, test } from "@playwright/test";
import { serve } from "./fixtures/wave2-e";

test("Wave 4 — Day-0 fleet.init preview & confirm and immediate GET /api/doctor", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await serve(page, {
    "auth/session": {
      interactive: true,
      mode: "local_interactive",
      csrf_token: "test-token",
    },
    shell: {
      meta: { config_loaded: false },
      hosts_meta: {
        local: {
          profile: "laptop",
          connection_kind: "local",
          roles: [],
          resources: { max_concurrent_workers: 4, min_free_disk_gb: 20 },
        },
      },
      topology: {},
      schedules: [],
    },
  });
  let confirmed = false;
  await page.route("**/api/shell", (route) =>
    route.fulfill({
      json: {
        meta: { config_loaded: confirmed },
        hosts_meta: {
          local: {
            profile: "laptop",
            connection_kind: "local",
            roles: [],
            resources: { max_concurrent_workers: 4, min_free_disk_gb: 20 },
          },
        },
        topology: {},
        schedules: [],
      },
    }),
  );
  await page.route("**/api/status", (route) =>
    route.fulfill({
      json: {
        governor: { state: "RED", reasons: ["RAM at 94%"] },
        hosts: [
          {
            id: "local",
            data: {
              metrics: {
                ram_used_bytes: 34e9,
                ram_total_bytes: 36e9,
                swap_used_bytes: 0,
                free_disk_bytes: 118e9,
              },
            },
          },
        ],
      },
    }),
  );
  await page.route("**/api/doctor*", (route) =>
    route.fulfill({
      json: {
        host: "local",
        outcome: "pass",
        checks: [
          {
            id: "git",
            outcome: "pass",
            detail: "available on PATH",
            fix_hint: null,
          },
          {
            id: "free_disk",
            outcome: "pass",
            detail: "118.40 GiB available",
            fix_hint: null,
          },
        ],
        host_checks: [],
      },
    }),
  );
  await page.route("**/api/actions/plan", (route) =>
    route.fulfill({
      json: {
        plan_id: "plan-fleet-init-1",
        action_id: "fleet.init",
        tier: "preview",
        confirm_label: "Create fleet config",
        summary: "Create user fleet config (laptop, up to 4 workers)",
        command_preview: "keel init --profile laptop --write",
        blast_radius:
          "Creates one new 0600 fleet.yaml in your user config directory; refuses to overwrite existing files",
        affected_paths: ["/home/demo/.config/keel/fleet.yaml"],
        expires_utc: "2026-12-17T07:05:00Z",
        requires_confirm: true,
        preview: {
          profile: "laptop",
          rendered_yaml: "schema_version: '2'\nrung: 1\n",
        },
      },
    }),
  );
  await page.route("**/api/actions/confirm", (route) => {
    confirmed = true;
    return route.fulfill({
      json: {
        receipt_id: "rcpt-init-1",
        plan_id: "plan-fleet-init-1",
        action_id: "fleet.init",
        status: "succeeded",
        summary: "Create user fleet config (laptop, up to 4 workers)",
        output_preview: '{"applied":true}',
        created_utc: "2026-12-17T07:00:00Z",
      },
    });
  });

  await page.goto("/#/overview");
  await page.getByRole("button", { name: "Create fleet config" }).click();
  const drawer = page.locator("#drawer");
  await expect(drawer).toContainText("Review change");
  await expect(drawer).toContainText("What this creates");
  await expect(drawer).toContainText("Generated fleet.yaml");
  await expect(
    drawer.getByRole("button", { name: "Confirm & Run" }),
  ).toHaveCount(0);
  await expect(
    drawer.getByRole("button", { name: "Discard plan" }),
  ).toHaveCount(0);
  await expect(drawer.getByRole("button", { name: "Cancel" })).toBeVisible();
  await drawer.getByRole("button", { name: "Create fleet config" }).click();
  await expect(drawer).toContainText("Result");
  expect(confirmed).toBe(true);

  await drawer.getByRole("button", { name: "Close" }).click();
  await page.getByRole("button", { name: "Details" }).click();
  await expect(drawer).toContainText("Local checks");
  await expect(drawer).toContainText("118.40 GiB available");
  await expect(drawer).not.toContainText("Plan → Confirm");
});

test("Wave 4 — Projects catalog.init preview & Tracing auth_init", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await serve(page, {
    "auth/session": {
      interactive: true,
      mode: "local_interactive",
      csrf_token: "test-token",
    },
    projects: {
      projects: [
        {
          name: "sample-app",
          path: "/workspace/sample-app",
          kind: "unlinked",
          health_score: 76,
          delivery: { branch: "main", worktree_count: 1, stack: ["rust"] },
          stage_0: { broken_doc_links: 0 },
          hub_audit: { missing_sections: [] },
        },
      ],
    },
    traces: {
      status: "auth_required",
      source_backend: "mlflow",
      traces: [],
    },
  });
  const plannedActions: string[] = [];
  await page.route("**/api/actions/plan", async (route) => {
    const body = route.request().postDataJSON() as { action_id: string };
    plannedActions.push(body.action_id);
    if (body.action_id === "catalog.init") {
      return route.fulfill({
        json: {
          plan_id: "plan-cat-1",
          action_id: "catalog.init",
          tier: "preview",
          confirm_label: "Create catalog entry",
          summary: "Create catalog-info.yaml for sample-app",
          command_preview:
            "keel catalog init --repo /workspace/sample-app --apply",
          blast_radius:
            "Creates one new catalog-info.yaml in the selected workspace repository",
          affected_paths: ["/workspace/sample-app/catalog-info.yaml"],
          expires_utc: "2026-12-17T07:05:00Z",
          requires_confirm: true,
          preview: {
            project: "sample-app",
            rendered_yaml:
              "apiVersion: backstage.io/v1alpha1\nkind: Component\n",
          },
        },
      });
    }
    return route.fulfill({
      json: {
        plan_id: "plan-auth-1",
        action_id: "tracing.auth_init",
        tier: "preview",
        confirm_label: "Set up trace sign-in",
        summary: "Set up MLflow trace sign-in for keel-reader",
        command_preview:
          "keel tracing auth init --config fleet.yaml --provision --apply",
        blast_radius: "Preflights local credentials path permissions",
        affected_paths: ["/home/demo/.config/keel/mlflow-reader.json"],
        expires_utc: "2026-12-17T07:05:00Z",
        requires_confirm: true,
        preview: {
          status: "planned",
          steps: [
            "Verify credentials path permissions",
            "Create or update read-only user keel-reader",
          ],
        },
      },
    });
  });

  await page.goto("/#/projects");
  await page
    .getByRole("button", { name: "Create catalog entry for sample-app" })
    .click();
  const drawer = page.locator("#drawer");
  await expect(drawer).toContainText("Generated catalog-info.yaml");
  await expect(
    drawer.getByRole("button", { name: "Create catalog entry" }),
  ).toBeVisible();
  await drawer.getByRole("button", { name: "Cancel" }).click();

  await page.goto("/#/flows");
  await page.getByRole("button", { name: "Set up trace sign-in" }).click();
  await expect(drawer).toContainText("What happens");
  await expect(
    drawer.getByRole("button", { name: "Set up trace sign-in" }),
  ).toBeVisible();
  expect(plannedActions).toEqual(["catalog.init", "tracing.auth_init"]);
});
