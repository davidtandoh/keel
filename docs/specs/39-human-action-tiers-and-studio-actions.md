# Spec 39: Human Action Tiers and Tier A Studio Actions

- **Linked ADR:** ADR-0040
- **Status:** Implemented
- **Approved:** 2026-12-17

The `housekeep.safe_reclaim` preview binds each host and status to its sorted
Tier 1 category and path pairs. Byte estimates are informational. A changed
target list requires a new plan.

## Problem

Keel Studio routes guarded mutations through `/api/actions/plan` and
`/api/actions/confirm`, which is the right server boundary, but the UI exposes
those mechanics verbatim (`(Plan → Confirm)` on buttons,
`Action plan · step 1 of 2` drawer headings, `Awaiting confirm` badges, and
generic `Confirm & Run` / `Discard plan` labels). Humans should see clear,
risk-proportional actions rather than protocol machinery.

In addition, four existing Rust CLI capabilities have no Studio API or action
wrapper yet:

1. `keel doctor` (read-only readiness checks)
2. `keel init --write` (hardware-sized `fleet.yaml` creation)
3. `keel catalog init` (repo-local `catalog-info.yaml` creation)
4. `keel tracing auth init` (MLflow reader auth preflight and setup)

## Requirements

### 1. Three-tier Human Action Model

Every Studio action belongs to one of three tiers:

| Tier | Wire value | Examples | User experience |
|---|---|---|---|
| Tier 1 | `immediate` | `GET /api/doctor`, live view refresh, transcript read | Runs in one click; shows results inline with no confirmation dialog. |
| Tier 2 | `preview` | `fleet.init`, `catalog.init`, `setup.*`, `security.watchdog`, `tracing.canary`, `tracing.auth_init`, `retro.pin_trace` | Opens a preview sheet ("Review change") showing what will be created or updated, YAML/file preview when present, one action-specific verb button, and `Cancel`. |
| Tier 3 | `confirm` | `housekeep.safe_reclaim`, `inspect.clean`, `host.tune_resources`, `host.onboard`, `fleet.sync`, `fleet.deploy_self*`, `job.dispatch`, `project.evaluate` | Opens an explicit safety review ("Review before running") showing what can be touched or deleted, affected paths, one action-specific verb button, and `Cancel`. |

Studio UI requirements:

- Remove `(Plan → Confirm)` suffixes from visible buttons and eyebrow labels.
- Replace `Action plan · step 1 of 2` with plain tier-appropriate headings and
  `Receipt · step 2 of 2` with `Completed` / `Result`.
- Replace `Confirm & Run` with an action-specific human verb (such as
  `Create fleet config`, `Create catalog entry`, `Delete reclaimable files`,
  `Clean findings`, `Save thresholds`, `Start Codex`, `Sync fleet`,
  `Send test trace`, `Run security scan`, `Set up trace sign-in`).
- Replace `Discard plan` with `Cancel`.
- Tuck protocol details (`action_id`, `plan_id`, expiry timestamp, raw CLI
  `command_preview`) into a collapsed `Details` disclosure on every action
  sheet.
- Preserve safety invariants: never auto-confirm mutating actions on click, and
  keep read-only / token-required console modes fail-closed.

### 2. Additive `/api/actions` and Plan Metadata

- Each catalog item returned by `GET /api/actions` adds:
  - `tier`: `"immediate" | "preview" | "confirm"`
  - `confirm_label`: non-empty concise verb phrase
- Each plan returned by `POST /api/actions/plan` includes `tier` and
  `confirm_label` alongside all existing fields (`requires_confirm: true`,
  `plan_id`, `action_id`, `summary`, `command_preview`, `blast_radius`,
  `affected_paths`, `expires_utc`, `preview`).

### 3. `GET /api/doctor`

- Read-only `GET` endpoint (`POST` returns `405 Method Not Allowed`).
- Reuses `keel/src/doctor.rs` (`fleet_config` validation, `doctor::check`,
  `doctor::tailnet_listeners`, bounded local `doctor::isolation_posture`) under
  the existing diagnostic deadline.
- Returns JSON matching `keel doctor --json`:
  `{ host, outcome, checks, host_checks, cached, probe_duration_ms }`.
- Works cleanly with zero `fleet.yaml` (Day-0) and supports `?refresh=1`.
- Wired into Overview Day-0 (`Run doctor` / `openDoctor`), showing real
  pass/warn/fail checks and hints inline, with graceful fallback to
  `/api/status` on older servers.

### 4. `fleet.init` Guarded Action

- `action_id`: `"fleet.init"`, `tier`: `"preview"`,
  `confirm_label`: `"Create fleet config"`.
- Params: `{ profile?: "laptop" | "station" | "worker" }` (default `"laptop"`).
- Plan: probes local hardware, builds valid `schema_version: "2"` YAML using
  `init::budgets` and `init::manifest`, validates the user config path
  (`XDG_CONFIG_HOME/keel/fleet.yaml` or `~/.config/keel/fleet.yaml`) has
  trusted non-symlink ancestors and does not already exist, and returns
  `preview: { profile, path, resources, rendered_yaml }` plus `sha256` digest.
- Confirm: re-verifies absence and digest, creates private `0o700` parent
  directory if needed, atomically writes `0o600` file via `O_CREAT | O_EXCL`,
  and returns `{ applied: true, path, profile, resources }`.
- Wired into Overview Day-0 `Create fleet config` when `fleet.init` is present
  in `/api/actions` (falling back cleanly to Setup Hub otherwise).

### 5. `catalog.init` Guarded Action

- `action_id`: `"catalog.init"`, `tier`: `"preview"`,
  `confirm_label`: `"Create catalog entry"`.
- Params:
  `{ project: string, lifecycle?: "production" | "experimental", system?: string }`.
- `project` is validated with `jobs::valid_slug` and resolved exclusively under
  a [workspace root](../cli-reference.md#workspace-roots) (matching `project.evaluate`).
- Plan: invokes `catalog::plan_catalog_init`, refuses existing
  `catalog-info.yaml`/`.yml` and refuses `estate_override` repos with a clear
  message pointing to `keel catalog init --repo ... --estate-dir ...`, and
  returns `preview: { project, path, stack, ci_present, estate_override, rendered_yaml }`
  with `sha256` digest.
- Confirm: re-runs `catalog::plan_catalog_init`, checks digest match, applies
  via `catalog::apply_catalog_init(&plan, None)`, and returns the receipt.
- Wired into Projects `Create catalog entry` when `catalog.init` is available
  (preserving the guide drawer fallback on older servers or estate overrides).

### 6. `tracing.auth_init` Guarded Action

- `action_id`: `"tracing.auth_init"`, `tier`: `"preview"`,
  `confirm_label`: `"Set up trace sign-in"`.
- Params: `{ username?: string, provision?: boolean }`
  (defaults: `"keel-reader"`, `true`).
- Never accepts passwords in HTTP params and never writes secrets into plans or
  receipts.
- Plan: verifies `topology.tracing` uses MLflow and a safe URL, preflights
  credentials file and parent directory permissions (refusing symlinks or
  group/world-readable modes), reports current auth probe state and whether
  server env credentials are present (boolean only), and previews the steps.
- Confirm: if the required server env var (`KEEL_MLFLOW_ADMIN_PASSWORD` for
  provision, `KEEL_MLFLOW_PASSWORD` for store) is set, applies via
  `traces::auth_init` non-interactively; otherwise runs the safe preflight
  without touching `/dev/tty` and returns a structured guided receipt with the
  exact terminal command to run.
- Wired into Tracing (`Flows.tsx`) `auth_required` state when
  `tracing.auth_init` is available, keeping the `Advanced` CLI command fallback.

## Explicit Non-Goals

- `network.sample`: remains CLI/scheduled only (`keel/src/network.rs` forbids
  console-triggered network probes).
- Method benchmark/proposal/coordinator actions (`benchmark.plan`,
  `proposal.approve`, `proposal.rollback`, `host.set_coordinator`): deferred to
  a later specification.
- Automatic `fleet.yaml` overwrite via Studio: `fleet.init` strictly refuses
  existing files.

## Verification

- `python3 scripts/check_keel_records.py --before 39` passes.
- Offline deterministic Rust tests cover `GET /api/doctor`, `fleet.init`
  (preview, apply, existing-file refusal, symlink refusal), `catalog.init`
  (preview, apply, traversal refusal, existing-file refusal),
  `tracing.auth_init` (plan + non-TTY guided confirm + secret-free receipts),
  and `/api/actions` `tier` / `confirm_label` metadata.
- Studio unit tests (Vitest), typecheck (`tsc --noEmit`), Prettier, bundle
  budget (`<= 650 KiB` brotli), Playwright E2E suite, and dark/light visual
  inspection at `1440×900` all pass.

## Reopened for the January v1 cut

The owner approved reopening this specification on 2026-12-20 for the January v1 cut: Studio status and doctor APIs report current emergency-stop controls while preserving cached resource evidence.
Implemented locally in Wave W2a.

### Wave W2a implementation evidence

Effective admission preserves resource evidence while reflecting external stop and
resume controls. Governor, advisor, MCP projection and warm Studio cache tests
cover this behavior. Live pressure experiments remain separately authorized.
