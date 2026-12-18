# 27 · Studio Quiet Craft, less text, and high-signal visuals

Status — Implemented

Decision record — ADR-0028

## Problem

Keel Studio views (`Overview`, `Method`, `Flows`, `Matrix`, `Projects`, `Workers`, and inspector drawers) carry over a hundred multi-sentence explanatory blocks inline. First-time and repeat operators read through walls of text instead of scanning live state, timelines, and one-click actions.

## Requirements

### 1. Accessible `<InfoTip>` & Less-Text Copy Budget

- Add `<InfoTip label="..." text="..." />` in `keel/ui-src/src/components/kit.tsx` with accessible button semantics (`aria-expanded`, keyboard toggle, Escape dismiss, concise tooltip/popover styling in `base.css`).
- Remove 60–75% of inline tutorial `<Hint>` and `<p>` blocks across `Overview.tsx`, `Method.tsx`, `Flows.tsx`, `Matrix.tsx`, `Projects.tsx`, `Workers.tsx`, and `console/inspectors.tsx`.
- Keep concise section headers (`<= 6` words where practical), single-line card metadata, explicit error diagnostics, and `Plan -> Confirm` safety copy intact; relocate definitions (such as L0/L1 budgets, replay semantics, cold-swap telemetry, and optional provider setup notes) into `<InfoTip>`.

### 2. High-Signal Telemetry Visuals (`ActivityTimeline` & Sparklines)

- Add a pure SVG/CSS `ActivityTimeline.tsx` component rendering a compact parallel-worker swimlane strip on `Overview` / `Workers` (grouped by harness and host, color-coded for `working`, `idle`, and `waiting`, clicking a track pins/opens the worker in Watch Dock).
- Add lightweight inline SVG micro-visuals (ratio bar / sparkline) to Overview KPI cards (`Machines`, `Workers`, `Quota`) so capacity and usage scan immediately without extra sentences.

### 3. Quiet Craft Light & Dark Tokens (`tokens.css`)

- Align Light Mode to warm stone (`--paper: #f5f5f4`, `--card: #ffffff`, `--ink: #181d16`, `--rule: rgba(24, 29, 22, 0.12)`) and Dark Mode to warm charcoal (`--paper: #10120f`, `--card: #181a17`, `--ink: #f1f0ec`), keeping valid six-digit `--gl-*` hex tokens for `Floor.tsx`.

## Verification

- `pnpm run typecheck`, `pnpm exec vitest run` (covering `<InfoTip>` and `ActivityTimeline`), `pnpm run build`, and `pnpm exec playwright test` all pass under `keel/ui-src`.
- Full Rust `cargo test --locked` (including `ui_bundle`) passes with updated embedded `ui-dist` assets.
