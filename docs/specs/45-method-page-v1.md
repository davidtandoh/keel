# Spec 45: Method Page v1 — Audit, Contracts, and Evidence Honesty

- **Linked ADR:** ADR-0046
- **Status:** Approved
- **Date:** 2026-12-21

## Problem

The Keel Studio **Method** workspace evolved across several specifications
(Specs 06, 07, 12, 26, 33, 36, 40, and 41). Each slice added valuable panels
and endpoints, but the workspace has never been audited end-to-end as a single
product contract.

This audit uncovered five structural defects that undermine operator trust:

1. **Corrupted percentage scaling (K12):** Magnitude-based rescaling turned a
   genuine `1%` backend value into `100%` in the Retro ledger.
2. **Unstated single-host vs multi-host scope:** Local-only probes, unreachable
   coordinator hosts, and incomplete telemetry samples can appear healthy,
   complete, or unused across multi-host fleets.
3. **Unlabelled demo and synthetic evidence:** `--demo` mode sets `meta.demo`,
   yet no banner or badge marks simulated Method data as non-live.
4. **Silent error suppression:** Missing or failed `/api/slo`, `/api/retro`,
   and MCP proposal reads disappear or fall back to reassuring empty states.
5. **Conflicting L0 budgets, flat layout, and ungated actions:** Four different
   L0 line budgets coexist, six large sheets stack without triage hierarchy,
   and several mutating controls ignore `/api/actions` capability gating.

This specification records what exists today, fixes K12 explicitly, and defines
testable v1 acceptance criteria. The owner has approved Spec 45 / ADR-0046 for
full v1 implementation (AC-1 through AC-10).

## Current State Audit

### UI Surfaces

| File | Current Responsibility |
| --- | --- |
| `keel/ui-src/src/views/Method.tsx` | Workspace shell, 3 panes (`skills`, `memory`, `mates`), subbar actions, Rule projection fan, Hook gate conveyor, Skill heatmap & drawer, Coordinator cards |
| `keel/ui-src/src/views/MethodEvidence.tsx` | `ExperimentsSheet`, `ProposalsHousekeepSheet`, `RetroLedgerSheet`, percentage/rate formatters, trace resolvability helpers |
| `keel/ui-src/src/views/MethodHealth.tsx` | Popover reading `/api/slo` for Reliability, Safety, and Autonomy |
| `keel/ui-src/src/views/MethodMemory.tsx` | L0/L1/L2 funnel pyramid, hot instructions list, skill health bar, L2 session vault, bloated session list |
| `keel/ui-src/src/views/Impact.tsx` | Session latency percentiles and matched trial comparison drawer |
| `keel/ui-src/src/views/Proposals.tsx` | KB proposal inbox snapshot viewer (`method.proposals`) |

### Backend Producers and Routes

| Route | Producer | Actual Scope Today |
| --- | --- | --- |
| `GET /api/method` | `keel/src/method.rs` (`discover_method`) | Local kit, projections, rules, hooks, playbooks, packs, subagents, impact, KB proposals; skills optionally merge SSH `HostTelemetry` |
| `GET /api/retro` | `keel/src/ratchet.rs` (`retro_overview`) | Local `~/.keel/evals/frozen-findings.jsonl` and `~/.keel/frozen-findings.jsonl` only |
| `GET /api/method-evidence` | `keel/src/ui.rs` (`load_method_evidence_default`) | Local `KEEL_EVIDENCE_DIR` / state dir (`benchmarks/`, `experiments/`, `proposals/`, MCP queue) only |
| `GET /api/housekeep` | `keel/src/ui.rs` (`load_housekeep_snapshot`) | Local host dry-run snapshot (`housekeep::run_local`) only |
| `GET /api/slo` | `keel/src/slo_status.rs` (`collect`) | Local state receipts and local/workspace milestones only |
| `GET /api/coordinators` | `keel/src/coordinators.rs` (`collect`) | SSH/local probe across hosts with a configured coordinator checkout |
| `GET /api/sessions` | `keel/src/sessions.rs` (`summary`) | Local harness transcripts only |
| `GET /api/advise` | `keel/src/advise.rs` | Local/fleet advice including `backpass_hygiene` and `method_and_skills` |

### Related Existing Records

- **Specs:** 06 (skill evidence & release), 07 (isolated experiments, offline
  plan), 33 (retro vocabulary & skill attribution), 36 (composable Method Pack
  & demo seed), 41 (bounded paired ablation & benchmark runner).
- **ADRs:** ADR-0002 (separate method/engine/estate), ADR-0008 (isolated method
  experiments), ADR-0037 (Method Pack & demo seed), ADR-0042 (paired runner).
- **Docs:** `keel/docs/method-impact.md`.

## Audited Method Page v1 Gaps

### M1 · Ambiguous Percentage Rescaling (K12 — Fixed on This Branch)

- **Evidence:** Before this change, `keel/ui-src/src/views/MethodEvidence.tsx:820-824`
  defined `pct(value)` using `value <= 1 ? value * 100 : value`, and lines
  `865-872` applied `explicit <= 1 ? explicit * 100 : explicit` to
  `ratchet.code_guard_pct`.
- **Conflict:** Backend producers emit `*_pct` fields on a `0–100` scale:
  - `keel/src/ratchet.rs:267` emits `pass_rate_pct` as `verified * 100.0 / total`.
  - `keel/src/ratchet.rs:616-621` emits `code_guard_pct` and `skill_edit_pct`
    via `count * 100.0 / total.max(1)`.
  - `keel/src/demo_seed.rs:1400-1402` emits `code_guard_pct` and
    `pass_rate_pct` as `300 / total`.
- **Impact:** A genuine `1%` (`1`) rendered as `100%`, and `0.5%` (`0.5`)
  rendered as `50%`.
- **Status:** Fixed on this branch by replacing the heuristic with explicit
  `formatPercent` and `formatFractionPercent` contracts and regression tests.

### M2 · Single-Machine vs Multi-Machine Evidence Honesty

- **Local-only sources unlabelled:** `method.rs:1459-1461` (rule projections,
  rules, hooks), `ratchet.rs:50-56` (Retro ledger), `ui.rs:1061-1075,1388-1444`
  (housekeep and method evidence), `slo_status.rs:29-56` (SLO), and
  `sessions.rs:1-120` (L2 session vault) read only the Studio server host. None
  of their Method panels disclose local-only scope when a fleet declares
  multiple hosts.
- **Unreachable coordinator false-clean readings:** When a remote coordinator
  probe fails, `coordinators.rs:274-285` substitutes zeroed defaults
  (`agents_md_bytes: 0`, `agents_md_lines: 0`, `bloated_sessions: []`).
  `Method.tsx:872-909` still renders the `0 KiB / 0 ln` gauge and
  `"No session over 1 MiB."` below the unreachable warning banner, and
  `MethodMemory.tsx:669-677` prints `"No session is over 1 MiB."` across
  unreachable hosts.
- **Incomplete `TelemetryCoverage` schema & raw debug formatting:**
  `keel/src/method/telemetry.rs:34-43` omits structured `stale_hosts`,
  `incomplete_hosts`, and `window_days` fields (even though
  `demo_seed.rs:1476-1478` emits them). `keel/src/method.rs:1408` formats
  `stale_hosts` and `incomplete_hosts` with Rust `{:?}` debug syntax into
  `summary`.
- **Hardcoded 3-harness L2 vault & missing L1 coverage pill:**
  `MethodMemory.tsx:101-108` hardcodes `["claude", "codex", "antigravity"]`,
  dropping `kiro` and `cursor`. The L1 tier in `MethodMemory.tsx:480-526` does
  not show `telemetry_coverage` partial-coverage warnings alongside skill
  health counts.
- **Unsafe `isPartial` default:** When `method.telemetry_coverage` is absent
  (older server or incomplete payload), `Method.tsx:582-590` and
  `MethodMemory.tsx:388-396` default `isPartial` to `false` and reclassify
  zero-invocation dormant skills as `"unused"` rather than `"unobserved"` or
  `"not_seen_in_sample"`.

### M3 · Demo, Synthetic, and Fixture Provenance Honesty

- **Missing visible Demo badge:** `keel/ui-src/src/App.tsx:372` checks
  `e.shell?.meta?.demo === true` only to keep worker pins in memory. Neither
  `keel/ui-src/src/components/Strip.tsx:730-733` (which displays `"Live"`),
  `App.tsx`, nor any Method component displays a `"Demo"` or `"Simulated"`
  indicator.
- **Ambiguous simulated experiment provenance:** `keel/src/demo_seed.rs:742,1543`
  labels simulated experiment cards as `provenance: "ablation"` instead of
  identifying them as demo/synthetic fixtures.
- **Demo hook role omission:** `keel/src/demo_seed.rs:1470` omits `role: "guard"`
  on the demo `ci` hook, so `Method.tsx:213,440` renders it as an advisor tap.

### M4 · Silent Failure States and Error Transparency

- **Hidden SLO failures:** `MethodHealth.tsx:86` returns `null` when `/api/slo`
  is `null` or lacks `budget_state`, leaving no distinction between
  unconfigured, loading, and failed.
- **Suppressed MCP proposal queue errors:** `keel/src/ui.rs:1383` emits
  `mcp_proposals_error` when queue reading fails, but
  `ProposalsHousekeepSheet` (`MethodEvidence.tsx:520-790`) ignores that field
  and can render `"Nothing to review."`.
- **Opaque `/api/retro` failures and schema drift:** `store.tsx:579` turns 404
  and 500 responses alike into `retro = null`. `RetroLedgerSheet`
  (`MethodEvidence.tsx:908-1025`) renders raw `Object.entries(retro.eval)`
  scalars, and live `ratchet.rs:603-640` omits `resolvable_trace_ids` and
  `generated_utc`.
- **Conflated loading/error/empty states:** `Method.tsx:1174,1181` displays
  `"Method metadata unavailable."` and `"Coordinator probe unavailable."`
  identically while loading, on HTTP error, or when unconfigured.

### M5 · Conflicting L0 Budgets, Flat IA, and Action-Catalog Gating

- **Four conflicting L0 budgets:**
  - `200` lines in `keel/ui-src/src/console/model.ts:69` and
    `MethodMemory.tsx:148`.
  - `150` lines / `12 KiB` in `Method.tsx:74,881` and `coordinators.rs:286`.
  - `100` lines / `12 KiB` in `ratchet.rs:234-243`.
  - `100` lines in `method_pack.rs` (Spec 36).
- **Flat vertical layout & missing cues:** `Method.tsx:1103-1178` stacks six
  full sheets in `Method & Skills` with no summary triage strip. When
  `pakConfigured` is true, there is no `"Edit Method Pack"` button in the
  Method view. `Method.tsx:1020` computes `urgent` coordinator recommendations
  but never renders that count on the `Coordinator` tab.
- **Ungated actions & legacy action IDs:** `tracing.canary`,
  `component.check_pins`, `experiment.run`, and `experiment.propose`
  (`Method.tsx:1084-1100`, `MethodEvidence.tsx:287-300`) are not gated on
  `/api/actions` capability or interactive session state.
  `MethodMemory.tsx:375,424` dispatches legacy `backpass.run` with hardcoded
  `dry_run: false` rather than `retro.run`.

## Percentage and Rate Field Contract (K12)

Magnitude-based rescaling (`value <= 1 ? value * 100 : value`) is prohibited in
Studio. Every numeric field MUST be formatted using the unit contract declared
by its producer:

| Scale | Formatter | Field Names / Patterns | Verified Producers |
| --- | --- | --- | --- |
| `0–100` percent (never rescaled) | `formatPercent(value)` | `ratchet.code_guard_pct`, `ratchet.skill_edit_pct`, `eval.pass_rate_pct`, `*_pct`, `*_percent`, `floor_min_percent` | `keel/src/ratchet.rs:267,616-621`, `keel/src/demo_seed.rs:1400-1402`, `keel/src/coordinators.rs:133` |
| `0–1` fraction (always × 100) | `formatFractionPercent(value)` | `arm_a.rate`, `arm_b.rate`, `pass_rate_delta`, `*_rate`, `rate`, `gate_pass_rate`, `skill_coverage_rate`, SLO `rate` / `policy_compliance` | `keel/src/experiment_runner.rs:1346,1379`, `keel/src/ui.rs:1077-1189`, `keel/src/demo_seed.rs:744-747,1545-1551`, `keel/src/report.rs:68,225,589`, `keel/src/slo.rs:63,128-144` |

Non-finite or non-numeric inputs render `"—"`. Rounding uses `Math.round`.
Any new producer field carrying a percentage or rate MUST suffix its key with
`_pct` / `_percent` (0–100) or `_rate` (0–1).

## Single-Machine vs Multi-Machine Evidence Honesty

1. **Explicit scope badge per panel:** When a fleet declares more than one
   host, every panel backed by a local-only endpoint (`/api/retro`,
   `/api/method-evidence`, `/api/housekeep`, `/api/slo`, `/api/sessions`, and
   local projections/rules/hooks) MUST display a calm `"Local host"` scope
   pill. Panels aggregating multiple hosts display `"X/Y hosts sampled"`.
2. **Incomplete or stale coverage never implies zero:** Missing, unreachable,
   stale, or truncated host samples MUST surface a coverage warning and label
   zero-invocation skills as `"Not seen in sample"` or `"Unobserved"`, never
   `"Unused"`. Absent `telemetry_coverage` MUST be treated as partial/unknown,
   never complete.
3. **Unreachable coordinators hide false-clean metrics:** When
   `mate.reachable === false`, the card MUST hide the `0 KiB / 0 ln` gauge and
   replace `"No session over 1 MiB."` with `"Not probed — host unreachable"`.
4. **Structured coverage parity:** `TelemetryCoverage` in
   `keel/src/method/telemetry.rs` SHOULD expose structured `stale_hosts`,
   `incomplete_hosts`, and `window_days` fields and format human-readable text
   without Rust `{:?}` syntax.
5. **Non-silent error states:** Failed or unavailable reads for `/api/slo`,
   `/api/retro`, `/api/method`, `/api/coordinators`, or `mcp_proposals_error`
   MUST render explicit unavailable/error status states distinct from empty
   healthy queues or unconfigured optional features.

## Demo, Synthetic, and Fixture Provenance Rules

1. Whenever `shell.meta.demo === true`, Studio MUST display a persistent
   `"Demo · Simulated data"` indicator in the top bar (replacing or qualifying
   `"Live"`) so fixture output can never be mistaken for live fleet evidence.
2. Method sheets displaying `demo_seed.rs` payloads, `synthetic` receipts, or
   `operator_supplied` files MUST preserve and visibly display their provenance
   badge. Simulated runs in `--demo` mode MUST NOT claim live `ablation`
   provenance without also marking them as simulated/demo.
3. Demo fixtures MUST accurately mirror live field semantics (for example,
   setting `role: "guard"` on guard hooks in `demo_seed.rs`).

## Target Method Page v1 Requirements

- **Canonical L0 budget:** Adopt one shared constant (`100` lines / `12 KiB`
  target for startup instructions, matching `method_pack.rs`, `ratchet.rs`,
  `coordinators.rs`, and Studio `L0_BUDGET_LINES` / `L0_BUDGET_BYTES`).
- **Progressive hierarchy:** Provide a compact summary strip above the Method
  sheets highlighting coverage scope, Retro findings, pending proposals, and
  urgent coordinator items. Add an `"Edit Method Pack"` entry point when
  `pak_configured` is true, and show the `urgent` count badge on the
  `Coordinator` tab.
- **Open-set L2 session vault:** Render all harnesses reported by
  `sessions.by_harness` (including `kiro` and `cursor`) rather than a hardcoded
  3-harness list.
- **Action-catalog gating & clean IDs:** Gate mutating Method controls on
  `/api/actions` capability and interactive mode, and migrate
  `MethodMemory.tsx` from `backpass.run` (`dry_run: false`) to `retro.run`
  with preview-first default.

## Acceptance Criteria

- **AC-1 (K12 percent contract — implemented):** `formatPercent`
  and `retroLedgerTotals` never rescale values `<= 1`: `0 -> 0%`, `0.5 -> 1%`,
  `1 -> 1%`, `1.5 -> 2%`, `50 -> 50%`, `100 -> 100%`. Invalid inputs return
  `"—"`.
- **AC-2 (K12 fraction contract — implemented):**
  `formatFractionPercent` always multiplies by `100`: `0 -> 0%`, `0.5 -> 50%`,
  `1 -> 100%`. `ExperimentsSheet` renders `arm_a.rate`, `arm_b.rate`, and
  `pass_rate_delta` on the `0–1` fraction scale.
- **AC-3 (Scope labelling):** In a multi-host fleet config, every local-only
  Method panel renders an explicit `"Local host"` indicator; no local-only
  count is presented as a fleet-wide total.
- **AC-4 (Missing/stale host honesty):** When a host is missing, stale, or
  unreachable in `/api/method`, `/api/coordinators`, or `/api/sessions`, zero
  counts are labelled incomplete/unobserved/not probed and never `"Unused"` or
  `"No session over 1 MiB."`.
- **AC-5 (Demo labeling):** With `shell.meta.demo === true`, Studio displays a
  persistent demo/simulated badge and does not present fixture receipts as live
  fleet evidence.
- **AC-6 (Non-silent errors):** `MethodHealth` shows an explicit unavailable
  state when `/api/slo` fails; `ProposalsHousekeepSheet` surfaces
  `mcp_proposals_error` instead of `"Nothing to review."`; `/api/retro`
  distinguishes 404 (unconfigured) from 5xx/network errors.
- **AC-7 (Structured telemetry coverage):** `GET /api/method` emits structured
  `stale_hosts`, `incomplete_hosts`, and `window_days` fields and contains no
  Rust `{:?}` debug formatting in `telemetry_coverage.summary`.
- **AC-8 (Unified L0 budget):** One canonical L0 line/byte budget governs
  Method Pack, Method Memory, Retro ratchet, and documentation with zero
  conflicting constants.
- **AC-9 (Open-set L2 harnesses):** `MethodMemory` renders every harness key
  present in `sessions.by_harness` (including `kiro` and `cursor`).
- **AC-10 (Action gating & Retro ID):** Mutating Method actions disable cleanly
  when absent from `/api/actions` or in non-interactive mode, and Retro runs
  dispatch `retro.run` preview-first.

## Explicit Non-Goals

- Changing backend API route paths or removing backwards-compatible
  `backpass.*` CLI/action aliases.
- Auto-retiring skills, rules, or hooks without human `Plan -> Confirm` review.
- Multi-host distributed experiment execution (deferred past Spec 41 Phase 1).
- Re-architecting unrelated Studio workspaces (Overview, Workers, Security).

## Verification Plan

- **K12 regression (implemented):** `MethodEvidence.test.tsx` and updated
  `RetroTracing.test.tsx` assert both unit contracts across
  `0, 0.5, 1, 1.5, 50, 100`.
- **v1 implementation (implemented):** Unit and component tests in
  `MethodV1.test.tsx`, `MethodHealth.test.tsx`, `Wave2B.test.tsx`, and Rust
  unit tests cover multi-host scope pills, unreachable coordinator cards,
  missing `telemetry_coverage`, `meta.demo` banner, `mcp_proposals_error`,
  `/api/slo` outage state, `/api/retro` 404 vs 5xx handling, unified L0
  budget, open-set L2 harnesses, and `/api/actions` gating. Live multi-host
  browser verification remains separate.
