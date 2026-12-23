# Spec 04: Runtime Consolidation, Worktree Ergonomics, and Fleet Hygiene

- **Status:** Implemented
- **Date:** 2026-12-05
- **Decision records:** ADR-0003, ADR-0006
- **Terms:** `Glass`, `Session backend`, `Herdr`, `Fork`

---

## 1. Problem and Goals

Several overlapping third-party utilities still cause cross-host drift and
fragility across the fleet:

1. **Node.js Quota Fragility (`quota-axi`):** A single Homebrew `node`/`llhttp`
   upgrade broke every profile quota probe on a macOS host.
2. **Overlapping Worktree Tools (`treehouse`):** `keel worktree` already owns
   atomic leases and dirty-tree guards, while `treehouse` drifts across hosts.
   Meanwhile, newer agent worktree utilities (`Worktrunk`, `Clash`, `gwq`,
   `gtr`) introduced high-value patterns worth absorbing natively.
3. **Unpinned Mobile Glass (`omnigent`):** Version drift (`0.3.0` vs `0.23.0`)
   persists across hosts without an explicit role boundary.
4. **Pending Fleet Hygiene:** Tracking server runs MLflow `3.15.2` (latest
   `3.18.0` adds session-grouped Trace Explorer, daily analytics summaries, and
   Automatic Issue Detection), and the method kit's `ship` skill clashes with
   Anthropic's built-in `/ship` command.

This specification consolidates those surfaces onto Keel's single Rust spine
and closes the remaining hygiene items cleanly.

### Non-Goals

- Deleting user data, dirty worktrees, or historical receipts during tool
  retirement.
- Breaking backward compatibility for adopters who still opt into `quota-axi` or
  `omnigent`.

---

## 2. Native Rust Provider Quota Probing

### 2.1 Architecture (`keel/src/quota_native.rs`)

Move multi-window provider quota probing directly into Keel's Rust binary using
the existing HTTPS client with zero Node.js dependency:

- **Supported providers (pluggable probe registry):**
  - `claude`: reads active profile OAuth token from OS keychain/credentials
    metadata, queries usage endpoint, parses `5h`, `7d`, and model-tier (`Opus`)
    utilization + reset timestamps.
  - `codex`: reads configured Codex auth file and parses rate-limit windows.
  - `kiro`: reads Kiro CLI/OIDC session state and parses Pro credit utilization.
  - `gemini`: reads configured Gemini/Antigravity quota state when available.
- **Honest Auth Classification:** Preserve strict distinction between
  `sign_in_required` (missing credential item, exit 44), `keychain_locked`
  (locked keychain), and `unavailable` (network/API failure). Never collapse
  missing sign-in into a false keychain lock alarm. An expired OAuth token
  reports `stale` and keeps the last good snapshot when available. Run the
  provider CLI to refresh the token. Unset optional Kiro or Gemini state
  reports `not_configured`.
- **Optional quota adapter fallback:** Configurable via
  `quota.probe_mode: native | fallback_cli | cli_only` (default `native`).
  `KEEL_QUOTA_CMD` names the adapter executable. Without it, the CLI lane
  reports `not_configured`, and fleets use zero-Node native Rust probes. `KEEL_QUOTA_PROBE_MODE` overrides the fleet
  setting. Fallback replaces unavailable native rows with quota evidence
  from the CLI and preserves native auth and setup states.

---

## 3. Retiring `treehouse` and Upgrading `keel worktree`

### 3.1 High-Value Patterns Adopted from Peer Worktree Utilities

Before retiring `treehouse`, absorb four proven patterns from modern agent
worktree managers (`Worktrunk`, `Clash`, `gwq`, `gtr`) directly into
`keel worktree`:

1. **Bootstrap Sync (`.worktreeinclude`, from `Worktrunk`):** Declaratively copy
   or link allowlisted gitignored files (e.g., `.env.local`, local tool configs)
   into newly leased worktrees without leaking secrets to Git.
2. **Copy-on-Write Cache Cloning (from `Worktrunk`):** Use filesystem reflinks
   (`clonefile` on macOS APFS, `FICLONE` / `cp --reflink=auto` on Linux
   btrfs/XFS) when cloning heavy dependency directories (`target/`,
   `node_modules/`), falling back cleanly to standard setup hooks on other
   filesystems.
3. **Pairwise Merge-Conflict Prediction (`keel worktree conflicts`, from
   `Clash`):** Run read-only `git merge-tree --write-tree` pairwise across all
   active lanes of a repository and surface overlapping file conflicts in CLI
   and Studio UI *before* parallel workers finish and collide.
4. **Global Cross-Repo Index & Flat Path Naming (from `gwq` & `gtr`):**
   Flatten `/` in branch names into predictable sibling paths, expose a single
   `keel worktree status` view across all repositories, and bind worktrees
   directly to `session_backend` (`herdr`) panes.

### 3.2 Guarded `treehouse` Retirement

- Add `keel doctor --check-retirements` detecting leftover `treehouse` binaries,
  shell hooks, or orphaned worktree metadata.
- Provide a dry-run-first command (`keel worktree import --repo PATH [--apply]`)
  that leases clean, idle worktrees from `git worktree list`. It leaves dirty,
  locked and active trees untouched.

---

## 4. Explicit Role Boundary for `omnigent`

- Classify `omnigent` in `fleet-v2.yaml` under `optional_surfaces.mobile_glass`
  with an explicit pinned commit/version (`pinned_ref`) synchronized by
  `keel fleet sync` (eliminating cross-host version drift).
- Document explicit retirement criteria: once Spec 01 (`keel ui` v5 + `herdr`
  Takeover) verifies responsive mobile Tailscale usability across watch,
  nudge, and approval cards, `omnigent` can be retired via dry-run-first
  `keel eject --surface mobile_glass`.

---

## 5. Companion Maintenance Workstreams

Executed as bounded, separately verified pull requests in their owning repos:

1. **MLflow `3.15.2` → `3.18.0` Upgrade (Fleet Tracking Host):**
   - Back up tracking DB/artifact metadata before upgrade.
   - Upgrade MLflow to `3.18.0`, verify `/api/3.0/mlflow/traces/{id}` and
     `keel tracing hook` ingestion across all harnesses (Claude, Codex,
     Antigravity), and verify rollback path.
   - Enable session grouping and daily trace analytics summaries.
2. **Method Kit `ship` → `publish-pr` Disambiguation (Method Kit Repo):**
   - Rename `skills/ship/` → `skills/publish-pr/` (updating slash command and
     documentation) to eliminate collision with Anthropic's built-in `/ship`.
   - Update all internal script/test imports referencing
     `skills/ship/scripts/publication_authority.py`.
   - Add a guarded cleanup step for stale `.agent-kit-backups/ship-*` folders.
3. **Shell Completions & Optional Operator Toolkit Sync:**
   - Add `keel completions zsh | bash | fish` so operators get first-class
     tab-completion out of the box without hand-maintained shell scripts.
   - Add an optional `host_tools` baseline list in `fleet-v2.yaml` (e.g.,
     `herdr`, `just`, `bat`, `eza`, `tv`, `glow`, `spf`, `posting`) surfaced by
     `keel doctor` and `keel fleet sync --dry-run` so multi-host shell/TUI
     ergonomics stay consistent without bloating Keel itself.

---

## 6. Performance, Memory, and Bounded-Buffer Budgets

| Surface / Hot Path | Latency Budget | Memory / Size Budget | Bound / Guard |
|---|---|---|---|
| Native Rust quota probe (per profile) | `< 1.5s` cold; `< 5ms` cached (`90s` TTL) | `<= 256 KiB` response cap per provider | Bounded parallel fan-out (`max 4` concurrent HTTP calls); preserve last good snapshot marked `stale` on transient error |
| `keel worktree conflicts` pairwise matrix | `< 500ms` for `<= 6` active lanes | `<= 16 MiB` subprocess buffer | Bounded to `max_parallel_lanes <= 6` (`<= 15` pairs); read-only `git merge-tree`, never mutates working trees |
| CoW reflink bootstrap copy | `< 200ms` on APFS/btrfs | Zero extra RSS (kernel-level CoW) | Allowlisted paths from `.worktreeinclude` only; hard path-traversal rejection |

---

## 7. Verification and Conformance Gates

1. **Native Quota Tests (`cargo test --locked`):**
   - Offline JSON fixture tests for Claude (`5h`/`7d`/`Opus`), Codex, Kiro, and
     Gemini parsers plus `sign_in_required` vs `keychain_locked` classification.
   - Conformance test verifying zero credential values appear in serialized
     receipts, errors, or `/api/quota` responses.
2. **Worktree Ergonomics Tests:**
   - Integration tests in temporary Git repos for `.worktreeinclude` path
     traversal rejection, flat branch-to-path naming, `git merge-tree` conflict
     matrix detection (clean pair vs colliding pair), and dirty-worktree
     preservation during `migrate-treehouse`.
3. **Companion Maintenance Verification:**
   - Live smoke test of MLflow `3.18.0` trace round-trip across all 3 harnesses.
   - Full method kit test suite green after `ship` → `publish-pr` rename with zero
     dangling references to `skills/ship/`.

---

## 8. Implementation Slices

1. **Slice 4A — Native Rust Quota Probing:** Implement `quota_native.rs`,
   provider fixtures, `probe_mode` config, and zero-leak conformance guards.
2. **Slice 4B — `keel worktree` Upgrades & `treehouse` Retirement:** Add
   `.worktreeinclude`, CoW reflink helper, `keel worktree conflicts` matrix,
   `keel worktree status`, and dry-run `migrate-treehouse`.
3. **Slice 4C — `omnigent` Version Pinning:** Wire `optional_surfaces.mobile_glass`
   into `keel fleet sync` drift checks.
4. **Slice 4D — MLflow `3.18.0` & Method Kit `publish-pr`:** Execute the two companion
   maintenance PRs/upgrades with rollback evidence.
