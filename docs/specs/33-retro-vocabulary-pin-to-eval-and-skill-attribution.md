# 33 · Retro vocabulary, 1-click Pin to Eval, and skill-to-trace attribution

Status — Implemented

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

- `cargo test --locked --test spec33_retro_ratchet` passes (`keel retro` + `keel backpass` parity, 5-harness dataset export, `retro.pin_trace` deduplication & symlink refusal, `GET /api/retro` attribution).
- `ui-src` `npm run typecheck`, `npm test`, and `npm run build` pass with zero errors.
