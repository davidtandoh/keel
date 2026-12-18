# 24 · Fleet pressure recovery, unified housekeeping, and 1-click remediation

Status — Implemented

Decision record — ADR-0025

## Problem

1. Pressured hosts (`Yellow` / `Red` on cold swap) offer no guided recovery in Studio, while `keel housekeep` (`5 KiB`) and `keel inspect` (`2.5 GiB`) surface conflicting reclaim totals, omit `swap_attribution.top_processes` (`cold_swap_holders: unknown`), and do not run remotely over SSH.
2. `Decisions` renders copy-only shell commands with mismatched `why` strings (blaming Agent Kit drift or unaligned tracing on Keychain/sign-in items) and leaves `trace_aligned` false when tracing is unconfigured.
3. `quota.rs` runs `quota-axi` with `TMPDIR=/dev/null`, causing Antigravity CLI `/quota` probe failures (`unavailable`) despite healthy local credentials.

## Requirements

### 1. Quota Probe Fix & Provider Normalization

- Remove `TMPDIR=/dev/null` from `quota-axi` subprocess invocations in `quota.rs`, allow a bounded interactive timeout (`7s`) with targeted `--provider agy` retry when `agy` returns zero windows, and display normalized labels (`Cursor`, `Antigravity`).

### 2. Accurate Account & Decision Diagnostics + 1-Click Remediation

- In `accounts.rs`: do not flag `trace_aligned = false` when `topology.tracing` is `None` or a host is unreachable; attach typed remediation descriptors (`action_id`, `action_params`, `run_host`, interactive vs automated flag).
- In `decisions.rs`: match `why` strictly to `auth_state` before secondary drift/tracing notes, drop markdown backtick formatting in plain prose hints, and emit loopback `action_id` bindings (`housekeep.safe_reclaim`, `inspect.clean`, `account.refresh_token`, `account.guided_auth`, `host.tune_resources`, `fleet.sync_preview`).
- Support `account.refresh_token` (`quota-axi --provider <p> --json` or keychain-safe refresh without printing tokens) and `account.guided_auth` (returns non-destructive terminal/URL sign-in instructions or spawns a clean local auth helper only when strictly on loopback after `Plan -> Confirm`).

### 3. Unified Pressure Recovery & Remote Housekeeping

- Wire live `swap_attribution.top_processes` into `housekeep::cold_swap_holders`.
- Merge allowlisted `inspect` reclaim findings (`broken_git_worktree`, `dead_codex_project`, `dev_cache`) into Tier 1 `housekeep` dry-run/apply so reclaimable byte totals are consistent across Studio.
- Support `keel housekeep --host <id|all>` and `POST /api/housekeep` / `housekeep.safe_reclaim` over strict SSH.
- Support guarded `host.tune_resources` (`cold_swap_ceiling_mb`, `yellow_max_background_workers`) with `Plan -> Confirm` atomic manifest updates.
- Preserve Spec 20 budgets (`<= 2s`, `<= 32 MiB`) and Spec 17 `CR-002` MCP redaction.

## Verification

- `keel/tests/spec24_recovery_remediation.rs` covering `quota-axi` without `TMPDIR=/dev/null`, `decisions` `why` text precedence, unconfigured tracing alignment, unified reclaim totals, remote housekeep, and `host.tune_resources`.
