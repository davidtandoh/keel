# 25 · Context-aware worker glass handoff and unified Studio setup hub

Status — Approved

Decision record — ADR-0026

## Problem

1. Overview `Setup` locks on `1/3 complete` (`keel doctor`) whenever any remote host is offline or a host is Swap RED, without explaining why or letting operators run diagnostics in-UI.
2. Clicking **Watch** adds workers to a minimized bottom dock with zero visible expansion; **Take control** requires a manual Task ID and Reason even for non-loop workers; workers lack REx auto-discovery or Omnigent session deep-links (`Open in Rex / Omnigent` for desktop & mobile).
3. Flows (Trace conduit, Backpass funnel), Machines (Schedules, Factory stack), and Method/Accounts show empty `Unconfigured` dead ends with no in-UI Setup Hub, while remote Linux hosts cannot deploy `keel` cross-OS (`Spec 23 Phase 2`) or report storage hygiene when `keel` is absent remotely.
4. Antigravity recent sessions lack readable previews (`preview: ""`), sidebar badge totals flicker between partial local and full fleet probes, and `Projects` surfaces detached `keel-workers/` scratch worktrees as top-level Context Hubs.

## Requirements

### 1. Setup, Watch Dock & Frictionless Takeover

- Overview `Setup` evaluates each step independently (manifest present, capacity/doctor health with clickable **Run doctor** / **Recover**, active agents seen) and explains pressure/offline blockers directly.
- Clicking **Watch** automatically expands/un-minimizes `WorkerDock`; unify drawer & dock affordances clearly.
- Workers probe `has_loop_lease`, `glass_kind` (`rex | omnigent | herdr | tmux | cli`), `glass_url`, and `glass_session`. On non-loop workers (`!has_loop_lease`), **Take control** auto-populates a sanitized target ID (`host-pid`/branch) and defaults an empty `reason` to `"Operator takeover"` on loopback.
- Auto-discover local/remote REx servers (`rex whoami` / `rex ls`) for live watch/capture streaming and surface 1-click **Open in Rex** / **Open in Omnigent** handoffs.

### 2. Unified Setup Hub (`setup_hub.rs`) & Flows / Factory Stack Uplift

- Add interactive `Plan -> Confirm` setup actions for:
  - `setup.tracing`: configure `topology.tracing` primary host, endpoint, and traced harness toggles (Claude, Codex, Antigravity), rendering **Antigravity** inside Trace Conduit.
  - `setup.schedules`: declare standard maintenance schedules and preview systemd/launchd templates.
  - `setup.method_root`: configure optional `method.kit_root` and `method.skill_roots`.
  - `backpass.run`: trigger bounded `keel backpass` analysis behind confirmation.
- Upgrade **Factory stack** (`adapters.rs::live_choices`) to run bounded `Mode::Check` health probes and offer setup navigation.
- Extract bounded human previews for Antigravity sessions (`sessions.rs`), fix partial-cache sidebar badge flicker in `ui.rs` / `store.tsx`, and filter `keel-workers/` / `.treehouse/` / `wt-*` scratch worktrees out of top-level `Projects` cards (fixing duplicate `worktrees` pills).

### 3. Spec 23 Phase 2 Cross-OS Release Deploy & Remote Hygiene Fallback

- `fleet_deploy.rs`: Resolve cross-OS `{aarch64,x86_64}-{apple-darwin,unknown-linux-musl}` release binaries/archives with SHA-256 and optional OpenSSH `ssh-keygen -Y verify` checks, bound to `fleet.deploy_self_release` preview hashes.
- `inspect.rs`: Return clear `keel_not_installed` vs `ssh_unreachable` diagnostics and fall back to bounded read-only Python SSH storage inspection when `keel` is not yet installed on the remote host.

## Verification

- `keel/tests/spec25_workers_glass_deploy.rs` and `keel/tests/spec25_setup_hub.rs`, Vitest component/view tests, and Playwright E2E coverage (`studio.spec.ts`).

## Reopened for the January v1 cut

The owner approved reopening this specification on 2026-12-20 for the January v1 cut: Setup Hub schedule rendering, target-side paths and unsupported-provider diagnostics. Set the status back to Implemented when this work merges.
