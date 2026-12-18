# 20 · Host housekeeping and graduated yellow admission

Status — Implemented

ADR-0021 covers housekeeping and admission.

```text
Host metrics + pressure state ─▶ Pressure-aware Governor ─▶ Pure Router
                                       │                       │
                    soft-Yellow + opt-in cap              Green > soft-Yellow
                    + healthy RAM/disk + no pressure      (Red/Unknown blocked)
                                       │
                                       ▼
                        Housekeeping nudge ──▶ keel housekeep
                     ┌───────────────────────────┼───────────────────────────┐
                     ▼                           ▼                           ▼
              Tier 0: Observe             Tier 1: Safe Reclaim       Tier 2: Propose
        (--dry-run default, bounded)    (allowlisted caches/leases)  (Spec 19 grant)
```

## Problem and motivation

[Spec 15](15-host-health.md) and ADR-0016
enforce a strict Green-only background admission gate
(`allow_background_spawns = false` on `Yellow` and `Red`), while default
`Resources` in `schema.rs` uses `max_swap_mb: 1024` (with
`critical_swap_bytes()` defaulting to `3 * max_swap_mb`, or `3072 MiB`, when
`red_swap_mb` is unset).

In multi-host workstation and server estates, hosts commonly retain
`1.1–3.5 GiB` of idle or cold paged swap alongside `9.5–45 GiB` of free RAM and
healthy disk space. Treating all swap bytes identically pins healthy hosts in
`Yellow` or `Red` on cold swap and starves background work even when capacity is
plentiful and no memory pressure is occurring.

Simultaneously, Keel currently has no bounded housekeeping path to actively
return hosts from `Yellow` back to `Green`. Stale unowned worktrees and scratch
clones, regenerable build/package caches, expired worker leases, tracing DB and
log bloat, and cold-swap attribution remain manual cleanup work.

## Alternatives considered

1. **Raise `max_swap_mb` and `red_swap_mb` globally.** Rejected because static
   swap inflation masks genuine thrashing on memory-constrained hosts and fails
   to reclaim disk, cache, and lease bloat.
2. **Allow unbounded `Yellow` background spawns and automatic cleanup.**
   Rejected because active-pressure `Yellow` hosts would thrash under new
   workers, and unguarded deletion could destroy dirty worktrees, primary
   checkouts, active leases, or live databases.
3. **Pressure-aware calibration, opt-in throttled `Yellow` admission, and
   tiered bounded housekeeping.** Preserves Spec 15's strict baseline by default,
   keeps `Red`/`Unknown` hard-blocked, separates cold swap from active pressure,
   and bounds automated cleanup strictly to verified safe targets.

## Pillar 1 · Pressure-aware health calibration

The governor and lightweight probe boundary must separate **cold/inactive swap
occupancy** from **active memory pressure** without violating
[Spec 17](17-memory-diagnostics.md):

1. **Preserve hot-path purity and bounded probes.** Ordinary governor
   (`governor::evaluate`) and routing hot paths must remain pure functions over
   lightweight host measurements and must never run process scans, descriptor
   walks, network calls, or subprocesses. Detailed process attribution remains
   confined to Spec 17's explicit bounded diagnostic path.
2. **Keep unknown metrics fail-closed.** Missing, unavailable, or invalid
   readings (`ram_used_bytes`, `ram_total_bytes`, `swap_used_bytes`,
   `free_disk_bytes`) stay unknown (`None`) and evaluate to `Red` (never
   coerced to `0`). Where active memory pressure is queried as a gating signal,
   an unavailable pressure sample remains `unknown` and cannot satisfy a
   relaxed admission gate.
3. **Separate active pressure from cold swap.**
   - **Active memory pressure** (`active_pressure = true`): observed via OS
     pressure signals already carried by lightweight host telemetry or bounded
     diagnostics—Linux PSI memory stalls (`psi_some_avg10` above threshold),
     macOS memory pressure warning/critical states, or low available RAM
     (`ram_used_percent >= max_ram_used_percent`).
   - **Cold/inactive swap**: `swap_used_bytes > max_swap_mb * MiB` while
     available RAM headroom is healthy (`ram_used_percent < max_ram_used_percent`),
     free disk is healthy (`free_disk_bytes >= min_free_disk_gb * GiB`), and
     active memory pressure is explicitly observed as absent
     (`active_pressure == false`).
4. **Combine thresholds without masking exhaustion.**
   - Critical RAM (`>= red_ram_used_percent`), critical disk
     (`< critical_disk_bytes()`), or missing core metrics always yield `Red`
     regardless of swap or pressure state.
   - Active memory pressure paired with elevated swap (`> max_swap_mb * MiB`) or
     critical swap (`> critical_swap_bytes()`) remains `Red` (or `Yellow` if
     within soft limits without critical thresholds) and marks the host
     ineligible for relaxed `Yellow` admission.
   - Cold swap above `max_swap_mb * MiB` with healthy RAM, healthy disk, and
     `active_pressure == false` classifies as a soft `Yellow` condition up to
     an explicit configured cold-swap ceiling (or `critical_swap_bytes()` when
     no separate cold-swap ceiling is set), surfacing a distinct reason such as
     `cold swap exceeds ... (no active pressure)` rather than masking swap
     usage.

## Pillar 2 · Graduated Yellow admission

Graduated admission relaxes the Green-only cliff only behind an explicit opt-in
policy knob on `Resources`:

1. **Policy knob and safe default.** Add `yellow_max_background_workers: u16`
   to `Resources` with default `0`. When `0`, `Yellow` admission remains
   strictly blocked (`allow_background_spawns = false`), preserving Spec 15's
   exact baseline behavior.
2. **Strict state ranking and hard blocks.**
   - `Green` hosts always rank strictly ahead of `Yellow` hosts in the router.
     Host affinity bonuses (`AFFINITY_BONUS`) must never allow a `Yellow` host
     to outrank an eligible `Green` host.
   - `Green` preserves full configured `max_concurrent_workers` and normal
     `worker_idle_timeout_s`.
   - `Red`, `Unavailable`, and `Unknown` host states always permit `0`
     background spawns and are never relaxed.
   - Foreground/urgent requests (`p0`/`p1`) keep their existing eligibility and
     checks unchanged.
3. **Conditions for soft-`Yellow` background admission.** A `Yellow` host may
   admit background work (`p2`, `p3`, batch, maintenance) **only** if every
   condition holds simultaneously:
   - `yellow_max_background_workers > 0`.
   - Host state is `Yellow` **solely** due to soft, non-thrashing thresholds
     (for example, cold swap above `max_swap_mb` or a non-critical soft
     warning) with healthy RAM and disk headroom above safety floors.
   - Active memory pressure is explicitly observed as absent
     (`active_pressure == false`; unknown pressure fails closed).
   - Known active worker count is strictly less than both
     `yellow_max_background_workers` and `max_concurrent_workers` (missing
     worker count fails closed).
4. **Throttled behavior and housekeeping nudge.** When a soft-`Yellow` host
   admits background work:
   - `recommended_worker_idle_timeout_s` is capped at
     `worker_idle_timeout_s.min(600)` (`<= 600 s`).
   - Governor and decision outputs emit a structured housekeeping nudge
     indicating that the host is running under throttled `Yellow` capacity and
     directing operators to `keel housekeep --dry-run --json`.
   - All existing stop controls, account/project boundaries, quota floors,
     host pinning, and CI budget preemptions remain enforced before and after
     governor checks.

### Local launch contract

`keel run -- COMMAND ...` and `jobs::spawn` for `WorkerDispatch` check local
stop flags before probing and again under the control lock. Use the
[selected fleet policy](22-vocabulary-simplification.md#first-invocation)
or local defaults when no file exists. Require `allow_background_spawns`
by default. Hold the lock through launch, then release it before waiting.

Only `keel run` accepts `--allow-yellow` for Yellow or `--override-governor`
for Yellow and Red. The flags are mutually exclusive. The override has no
short form. Reject `-y`. Neither flag bypasses a stop.

| Result | Exit code |
| --- | --- |
| Governor refuses pressure | 75 |
| Pause or block-new flag is active | 125 |
| Executable cannot start | 126 |
| Executable not found | 127 |
| Child launched | Child exit code, or 128 plus the signal number |

On a worker refusal, create no job and keep the unexpired plan available
for confirmation. After admission, mark the plan used once before creating
the job. Recheck stops in the detached runner. The
[admission tests](../../tests/admission_enforcement.rs) cover refusal,
retry, replay prevention and foreground exit codes.

## Pillar 3 · Tiered host housekeeping

Introduce `keel housekeep` with a strict three-tier trust boundary. Every
mutating command defaults to dry-run preview (`--dry-run` is implicit unless
`--apply` is passed explicitly).

### Tier 0 · Observe (`keel housekeep --dry-run --json`)

Read-only bounded scan reporting candidate reclaimables and host pressure
context without modifying files, processes, or leases:

- **Expired unowned worktrees & scratch clones:** inspect managed worktree and
  temporary clone roots, cross-checked against active `worker_leases` and
  registered Git worktree state. Ownership is never guessed from filenames
  alone.
- **Regenerable build and package caches:** inspect allowlisted build artifact
  directories (such as `target` directories outside primary repository
  checkouts and transient package cache directories) eligible for safe
  regeneration.
- **Expired or abandoned worker leases:** inspect stale leases using
  `keel workers reap --dry-run --json` and `reaper` process birth/boot-clock
  identity checks.
- **Cold-swap holders & orphaned subprocess candidates:** reuse Spec 17
  bounded read-only attribution (`SwapAttribution`, `top_processes`) as
  correlation only, never proof of fault or permission to signal.
- **Log, journal, and tracing store growth:** measure size and growth of
  tracing databases (such as `mlflow.db`), rotated logs, and retention timer
  status where configured.

### Tier 1 · Safe auto-reclaim (`keel housekeep --apply --tier safe`)

Executes only bounded, deterministic, reversible-by-regeneration cleanup on
explicitly allowlisted targets:

- **Eligible targets:** allowlisted regenerable caches outside primary
  checkouts, expired unowned scratch clones, and expired worker leases.
- **Pre-action revalidation:** immediately before deleting or reaping each item,
  re-verify regular path containment (`!is_symlink()`), absence of an active
  worker or worktree lease, and clean Git status.
- **Hard refusals:** always refuse and record in the report:
  - Primary repository checkouts.
  - Dirty Git worktrees (staged, unstaged, or untracked changes, or uncertain
    Git status).
  - Any target referenced by an active worker lease or live worktree lease.
  - Symlinked roots, symlinked targets, or paths escaping allowlisted roots.
- **Audit receipt:** append a JSONL audit record for every `--apply` run
  recording timestamp, tier, reclaimed items, `reclaimed_bytes`, `elapsed_ms`,
  and every refusal with its reason.

### Tier 2 · Propose and approve (never automatic)

High-impact or stateful actions are **never** performed automatically by
`keel housekeep --apply`, even under explicit flags:

- Process signals or kills (cold-swap holders, orphaned subprocesses).
- Stateful database compaction or vacuuming (such as `mlflow.db` or tracing
  SQLite stores).
- Removal of dirty Git worktrees or unmerged branches.
- Service restarts or system retention-timer reconfiguration.

Instead, Tier 2 findings emit hash-keyed remediation proposals aligned with
[Spec 19](19-benchmark-change-proposals.md) and
ADR-0020: prior-state-bound
proposals requiring explicit owner approval before any out-of-band or future
approved execution.

## Latency, memory, and privacy budgets

| Surface | Budget | Enforcement & failure behavior |
| --- | --- | --- |
| Governor + Router pure admission | `< 1 ms` across `32` hosts and `128` accounts | Pure in-memory calculation; zero network, subprocess, file I/O, or persistent state between calls |
| `keel housekeep` scan / reclaim | `<= 2 s` wall time, `<= 32 MiB` peak RSS | Hard entry cap, directory depth cap, and read size cap; incomplete or timed-out scans report `unknown` / `truncated` coverage, never empty-as-clean |
| MCP envelope projection | Spec 17 `CR-002` allowlist | Project only fixed status enums, numeric counts/bytes, and known category/cause labels; exclude hostnames, process names, PIDs, filesystem paths, commands, raw errors, and secrets |

## Acceptance matrix and negative cases

| Case | Condition | Expected outcome |
| --- | --- | --- |
| Green over soft-Yellow | Eligible `Green` host and soft-`Yellow` host with `AFFINITY_BONUS` | `Green` strictly wins; `Yellow` ranking penalty cannot be overcome by affinity |
| Default baseline preserved | Soft-`Yellow` host with `yellow_max_background_workers = 0`, p2 request | Hold (`allow_background_spawns = false`); Spec 15 strict behavior unchanged |
| Opt-in soft-Yellow admitted | `yellow_max_background_workers = 1`, `active_workers = 0`, healthy RAM/disk, `active_pressure = false`, cold swap `> max_swap_mb` | Admitted (`1` slot); `recommended_worker_idle_timeout_s <= 600`; housekeeping nudge emitted |
| Soft-Yellow cap reached | Same host with `active_workers = 1` and `yellow_max_background_workers = 1` | Hold (`0` spare `Yellow` slots) |
| Yellow under active pressure | `Yellow` with `active_pressure = true`, low RAM headroom, or `active_pressure` unknown | Hold (`allow_background_spawns = false`); unknown pressure fails closed |
| Missing worker count | Soft-`Yellow` with `yellow_max_background_workers = 1` and `active_workers = None` | Hold; missing count cannot prove spare capacity |
| Red / Unavailable / Unknown | Host `Red`, unreachable, or missing RAM/swap/disk metric (`None`) | Hold (`0` background spawns) regardless of `yellow_max_background_workers` or profile preference |
| Foreground request on Yellow | Urgent foreground (`p0`/`p1`) on `Yellow` | Preserves existing foreground eligibility and all stop/quota checks |
| Tier 0 bounded scan timeout | Directory scan hits entry cap or `2 s` deadline | Zero mutations; incomplete categories report `unknown` / `truncated` (never clean) |
| Tier 1 unsafe target refusal | Dirty worktree, primary checkout, active lease, or symlink inside scan root | Hard-refused and logged in audit receipt; target untouched on disk |
| Tier 1 safe reclaim | Expired unowned scratch clone and allowlisted cache with valid `--apply --tier safe` | Reclaimed; append-only JSONL audit records `reclaimed_bytes`, `elapsed_ms`, and refusals |
| Tier 2 never automatic | Process holder, `mlflow.db` bloat, dirty worktree, or service restart under `--apply --tier safe` | Never executed; emitted only as hash-keyed Spec 19 proposal |
| Performance & RSS gates | Synthetic `32`-host / `128`-account routing fixture + `housekeep` fixture | Admission `< 1 ms`; `housekeep` `<= 2 s` wall time and `<= 32 MiB` peak RSS |
| MCP redaction (`CR-002`) | `housekeep` / governor summary and error responses over MCP | Zero hostnames, PIDs, process names, paths, commands, or secrets present |

## Ownership, rollback, and reopening

- **Ownership:** Owner approves policy defaults and any future authority
  beyond Tier 1; Platform owns governor calibration, router integration,
  `housekeep` CLI/audit log, and MCP allowlist; Evaluation owns synthetic
  pressure fixtures and budget tests.
- **Rollback:** While `Proposed`, no runtime code exists to revert. After
  implementation, setting `yellow_max_background_workers = 0` disables graduated
  `Yellow` admission immediately, and reverting `keel housekeep` leaves
  governor, router, and worker leases unaffected.
- **Reopening conditions:** Reopen this spec and
  ADR-0021 if
  cold-swap calibration misses real paging stalls, if soft-`Yellow` workers
  cause interactive latency spikes, if Tier 1 allowlists need expansion, or if
  any Tier 2 action seeks automated execution.

## Amendment · Cold swap as telemetry (2026-12-15)

- `SYSTEM_PROBE` collects OS pressure telemetry on every status/host probe
  (`memory_free_percent` on Darwin; `psi_some_avg10` and `swap_total_bytes` on
  Linux), leaving `swap_total_bytes` unset on Darwin because macOS expands
  swapfiles dynamically against free disk.
- When `active_memory_pressure == Some(false)` alongside healthy RAM and disk,
  cold swap stays `Green` in governor, doctor, decisions, and Studio gauges
  unless an explicit `cold_swap_ceiling_mb` override is configured and
  exceeded.
- Fixed Linux swap-partition saturation gates independently at `>= 85%`
  (`Yellow`) and `>= 95%` (`Red`); active OS memory pressure gates admission
  at `Yellow` (or `Red` when critical swap, `psi_some_avg10 >= 25.0`, or
  `memory_free_percent <= 5` holds).
- Unknown pressure (`active_memory_pressure == None`) retains the legacy
  `max_swap_mb` / `red_swap_mb` conservative fallback.
