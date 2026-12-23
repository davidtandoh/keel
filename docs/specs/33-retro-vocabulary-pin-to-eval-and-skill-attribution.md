# 33 · Retro vocabulary, 1-click Pin to Eval, and skill-to-trace attribution

Status — Approved

Decision record — ADR-0034

## Problem

The internal `backpass` name is opaque to first-time readers, `backpass dataset` only supported three of five harnesses, and core closed-loop features (frozen findings ratchet, skill friction attribution, and 3-mode tracing selection) lacked a unified flow inside Studio.

## Requirements

### 1. `Retro` CLI Surface & 5-Harness Dataset Export (`main.rs`, `backpass.rs`, `ratchet.rs`, `actions.rs`, `ui.rs`)

- Rename primary CLI entry to `keel retro` while retaining `keel backpass` as a full backwards-compatible CLI alias (and keeping existing `backpass.*` action IDs functional alongside `retro.*`).
- Expand `DatasetOptions --harness` in `backpass.rs` to accept all five harnesses: `claude`, `codex`, `antigravity`, `cursor`, `kiro`.
- Add `ratchet::pin_trace(...)` and Plan → Confirm action `retro.pin_trace` to safely hash, redact, deduplicate, and append a trace finding to `.keel/frozen-findings.jsonl` (refusing symlinks cleanly).
- Add `ratchet::retro_overview()` served at `GET /api/retro`, exposing the Ratchet ledger summary, eval metrics, recent findings, and **Skill-to-Trace Attribution** (`skill`, `status`, `friction_ratio`, `top_loop_tools`, `attributed_trace_ids`, `remediation_tier`).

### 2. Quiet Craft Studio Upgrades (`ui-src/`)

- **`Flows` view:** Add a compact Trace Analytics strip (`Traces`, `Loop Rate`, `p50 / p95`, `Top Failing Tool`, backend badge), display `loop_fingerprint` alternating-cycle warnings inside Trace Story, add a 1-click **Pin to Eval** action button (`retro.pin_trace`), and update visible `Backpass` labels to `Retro` cleanly.
- **`Method` view:** Consume `/api/retro`; inside the Skill drawer, show attributed failing traces, repeated loop tools, cohort friction ratio, and an **"Inspect in Flows"** jump; add the **Retro Ratchet & Eval Ledger** card.
- **`SetupHubModal`:** Render a 3-mode Tracing Backend picker (`Local`, `Keel Hub`, `External Add-on: Langfuse / Phoenix / MLflow / OTLP`) showing prerequisites and previewed `keel tracing bootstrap` commands.

## Verification

- Verify CLI parity, dataset export, pin deduplication and symlink refusal with `tests/spec33_retro_ratchet.rs`.
- Verify the Studio changes with its typecheck, tests and build.

## Daily digest extension addendum

The extension is owner-approved for the January v1 cut on 2026-12-20. Existing aliases remain unchanged in this work.

The digest accepts either a UTC calendar date or a rolling 24-hour window.
It replaces one dated Markdown and JSON result in the Keel state directory.
With no date argument it uses the previous complete UTC day, including for
scheduled runs. Explicit current or future dates are marked partial. Rolling
windows use a separate `-window-24h` filename suffix.
Reports record timezone, source status and covered and missing hosts. Missing
or unreadable evidence is unknown coverage, never proof of zero activity.
Trace reads must expose truncation or exhaust pagination, including beyond
50 traces. Local hygiene is explicitly labelled “this host only”.

Scheduled Retro jobs invoke the resolved absolute Keel executable with
`retro digest`. Renderers warn and skip kinds without an implemented provider.
Validation covers empty, unreadable and truncated evidence, 51 traces,
per-day replacement, and render-only launchd and systemd output.

The implementation uses a bounded local inventory and the existing authenticated
MLflow reader, plus local harness sessions as a separate source.
Local trace inventory bounds are 512 directory entries, 256 accumulated traces,
and the existing byte and span budgets. MLflow pages at up to 100 rows per
request, with a ten-page and 1,000-row bound. Remaining pages are reported as
truncation. Unknown timestamps also make coverage
partial. Loop receipts use file modification time; the frozen-finding ledger
is a current snapshot rather than a dated event stream. Remote hosts remain
unknown without per-host verification. No SSH host collection is attempted.

Offline acceptance tests live in `tests/retro_digest.rs`, the Retro scheduler
case in `tests/ops_lifecycle.rs`, and Setup Hub schedule tests. These tests do
not install or load scheduled units.

Validation results belong in the implementation handoff.

## Reopened for the January v1 cut

The owner approved reopening this specification on 2026-12-20 for the January v1 cut: daily Retro digest coverage, time windows, source diagnostics and schedule correctness. Set the status back to Implemented when this work merges.
