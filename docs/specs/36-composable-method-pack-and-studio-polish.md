# 36 · Composable Method Pack, Studio polish, and deterministic filming seed

Status — Implemented

Decision record — ADR-0037

## Problem

1. Configuring engineering rules, skills, design packs, and CI gates in `Setup Hub → Method Kit & Skills` lacked fine-grained pack composition and live L0 context-budget feedback (`<= 100` lines).
2. Cross-model visual critique identified layout and hierarchy friction in Studio (`SetupHubModal` adjacent dropdowns, single-field dead rows, vertically stacked footer buttons, raw `$HOME` path leakage, `local` listed under remote hosts, ungrouped Method chips, truncated Flows titles, and lone Watch buttons on Workers).
3. Capturing reproducible product demos across all 8 Studio views required an offline, zero-PII deterministic seed (`keel ui --demo`).

## Requirements

### 1. Composable Method Pack Configurator (`keel/src/method_pack.rs`, `setup_hub.rs`, `actions.rs`)

- Scan configured/detected kit roots with bounded reads (refusing symlinks and files over `128 KiB`) and organize composable assets into categories (`rules`, `skills`, `playbooks`, `design-pack`, `hooks`).
- Expose `method.pack` inside `GET /api/setup` (`l0_line_budget: 100`, `estimated_l0_lines`, `estimated_l0_tokens`, and categorized assets with `l0_lines`, `selected`, `installed`) plus redacted `display_config_path` (replacing `$HOME` prefix with `~`).
- Filter local hosts cleanly out of `remoteExportHosts` (`Export from remote hosts`).
- Add guarded Plan → Confirm action `setup.method_pack` (`{ kit_root, selected_assets, enable_quiet_craft }`) returning preview diffs cleanly before writing state.

### 2. Studio UI Craft Polish (`keel/ui-src/`)

- **Setup Hub (`SetupHubModal.tsx` + `views.css`):**
  - `12–16px` column gap between adjacent selects (`Primary collector host` and `Trace engine`).
  - Pair `Experiment ID` beside `Endpoint URL` or group inside collapsible Advanced controls.
  - Single horizontal footer (`Close` ghost left, primary CTA right) plus top-right close button.
  - Display `display_config_path` (`~/.config/keel/fleet.yaml`), omit `local` from remote host exports, provide direct CTAs for unconfigured tracing / `Kiro` setup, and remove filler wording.
- **Overview & Machines / Workers / Flows / Method / Security:**
  - Elevate the primary `"needs attention"` alert card on Overview above secondary KPI tiles.
  - Make full Workers rows clickable (status dot + action verb) rather than relying solely on isolated buttons.
  - Wrap or widen Flows trace titles to prevent single-word truncation.
  - Group Method skill/friction chips by category (`friction`, `tier`, `tools`).

### 3. Deterministic Zero-PII Demo Seed (`keel/src/demo_seed.rs`, `ui.rs`)

- Add `--demo` flag to `keel ui` serving a deterministic 3-host zero-PII fleet (`macbook-pro`, `mac-mini`, `linux-box`) across `/api/overview`, `/api/hosts`, `/api/network`, `/api/workers`, `/api/floor`, `/api/traces`, `/api/retro`, `/api/method`, `/api/setup`, `/api/security`, and in-memory Plan → Confirm simulations (safe cleanup transitioning `linux-box` from amber to green, `retro.pin_trace` updating the Retro ledger).

## Verification

- `cargo test --locked --test spec36_method_pack_demo` passes (Method Pack discovery, L0 budget math, `setup.method_pack` Plan → Confirm, home-path redaction, and full `--demo` HTTP route determinism with zero private identifiers).
- Studio UI Vitest suite covers Setup Hub layout/redaction, Method Pack budget bar, Security view, and click-to-watch rows cleanly.
- `cargo test --locked public_tree` passes.
