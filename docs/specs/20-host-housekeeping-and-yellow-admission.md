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
     worker count fails closed). The count covers every process in the
     [harness registry](../../src/harnesses.rs) and omits its background helpers.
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

- **Unowned worktrees & scratch folders:** find linked worktrees through
  `git worktree list`, cross-checked against active `worker_leases`. Ownership
  is never guessed from a filename or location. See
  [uniform worktree rule](#uniform-worktree-rule).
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
  checkouts, orphaned `keel-*` temp entries, and expired worker leases.
  A linked worktree or a folder without Git is never a Tier 1 target.
- **Pre-action revalidation:** immediately before deleting or reaping each item,
  re-verify regular path containment (`!is_symlink()`), absence of an active
  worker or worktree lease, and clean Git status.
- **Hard refusals:** always refuse and record in the report:
  - Primary repository checkouts.
  - Dirty Git worktrees (staged, unstaged, or untracked changes, or uncertain
    Git status).
  - Any target referenced by an active worker lease or live worktree lease.
  - Symlinked roots, symlinked targets, or paths escaping allowlisted roots.
  - Any folder that holds repositories, or state Keel does not understand. See
    [container folders](#container-folders).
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
| Tier 1 safe reclaim | Orphaned `keel-*` temp entry and allowlisted cache with valid `--apply --tier safe` | Reclaimed; append-only JSONL audit records `reclaimed_bytes`, `elapsed_ms`, and refusals |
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

## MCP workload swap attribution

`keel_swap_workloads` is read-only and defaults to a local diagnostic.
It reports disjoint Linux cgroup-v2 top-level swap charges, optional nested
rows already included in those charges, coverage, sample time, available RAM
and memory stall observations. It does not change policy or perform cleanup.
The report deliberately emits fixed categories and per-sample numeric references
instead of raw cgroup, process, user, path, or service names. Supply `host_id` to select one existing host in the MCP server’s configured
fleet. Remote probing uses only the manifest’s trusted SSH connection and
the fixed read-only Python 3 probe; no address or command is accepted. If
SSH or Python 3 is unavailable, the result is explicitly unavailable.
macOS or a host without cgroup v2 reports unsupported. Partial or non-atomic
readings remain explicit: an unmatched remainder does not prove tmpfs ownership,
and a charge is never an estimate of reclaimable swap.
## Amendment · Swap is diagnostic only

This supersedes the swap admission rules above (absolute thresholds,
fixed Linux partition percentages, explicit cold-swap ceilings and
unknown-swap fallbacks). Existing swap configuration still parses for
compatibility and can inform diagnostics, but no swap observation, rate,
threshold or inferred owner is consulted by admission.

Use independent RAM and free-disk limits, native operating-system
memory-pressure signals, and existing workload limits. Unknown native
memory pressure holds background admission at least at Yellow, regardless
of whether swap is measured. Explicit operator controls are unchanged.
Darwin's native pressure signal remains valid; Keel does not evaluate
its paging inputs separately. Audit and Studio keep swap capacity,
pressure, and the actual admission reason separate.

### Pressure versus occupancy · Read-only evidence

Report swap occupancy, recent swap activity, memory pressure and background
admission as four independent facts. None of the swap facts changes admission.

- **Swap activity (`swap_io_quiet`):** On Linux, compare the kernel swap-in and
  swap-out counters across a bounded one-second sample. Sample only when a fixed
  partition is at least 85% full and memory pressure stall information (PSI)
  reads zero. Missing, malformed or incomparable samples are unknown, not quiet.
  Only the detailed inventory behind Doctor and Studio samples. The window
  overlaps the inventory work. Admission probes never wait for it.
- **Idle swap (`idle_swap_candidate`):** Set this read-only flag when the sample
  is quiet, PSI is zero, the worker count is known to be zero, RAM has at least
  4 GiB of headroom, the RAM and disk limits are met, and no advisory swap
  ceiling is exceeded. It describes nearly full but idle swap. It grants nothing.
- **macOS:** Use the native pressure signal, not a partition percentage. Swap
  headroom and activity stay unreported.
- **Studio:** Each machine row carries its own governor verdict, evaluated
  against that machine's limits. An operator stop applies to the local row.

Never admit work based on a sampled UI status, a process count or a lock scoped
to one Keel state directory. Using this evidence for admission would first need
a common host coordinator and an enforced per-attempt memory and time envelope.

## Amendment · Generic disk reclaim and worktree hygiene

This amendment extends Pillar 3. It keeps the three tiers.

### Scan budget

- `--budget-ms` (alias `--deadline-ms`) sets the time budget. The default
  is 20 s. Studio, decision, and MCP snapshots use 5 s. `--full` removes the
  time and entry limits. Depth stays capped at 256.
- Remote cleanup requires Keel. SSH allows the scan budget rounded up to
  whole seconds plus 10 seconds for connection setup and report transfer.
  Keel forwards the mode, tier, limits, roots, idle threshold and approvals.
  Remote paths refer to the remote host. Remote hosts report unavailable
  for `--full`, missing Keel or unsupported flags. There is no Python fallback.
- Every report carries `truncated`, `elapsed_ms`, and a `scan` block. A
  truncated category is never reported or reclaimed as clean. This replaces
  the fixed 2 s cap in the budget table above for operator scans.

### Symlink-safe sizing and reclaim

- Sizing uses `lstat` only. An internal symlink counts as a link and is not
  followed. It no longer aborts the scan of its target.
- A hardlinked file counts once, and only when every link is inside the target.
  Deleting one link of a file that is also linked elsewhere frees nothing.
  Links split between two targets are left out of both, so estimates err low.
- Reclaim unlinks internal symlinks, FIFOs, and sockets with descriptor-relative
  `unlinkat`. It still refuses a symlinked target root or path component,
  device files, and filesystem crossings.

### Uniform worktree rule

Every linked Git worktree follows the same rules, wherever it lives. No folder
name or location makes a worktree easier to delete.

```text
checkout found below a scan root
        │  .git file names its repository, inside or outside the roots
        ▼
git worktree list ──▶ merged clean ──▶ --approve-merged-worktrees
                 ├──▶ unmerged clean ─▶ --approve-unmerged-worktrees
                 └──▶ anything else ──▶ protected
```

Plain `--apply --tier safe` never removes a worktree. A checkout whose Git
directory is gone gets a refusal and a Tier 2 proposal. A `.git` file that Keel
cannot read, or a checkout that Git does not register at that path, is refused
as `git_status_uncertain`.

`cleanup.worktree_roots` in the fleet file lists extra directories to search,
for example a hidden pool folder whose repository sits outside the workspace
roots. `--worktree-root` adds one for a single run.

```yaml
cleanup:
  worktree_roots: ["~/pool", "/data/slots"]
```

- A path is absolute or starts with `~/`, which means the scanned home on each
  host. Parent traversal is rejected. A root that is a symlink, passes through
  one below home, or contains the home directory is refused. A missing root is
  skipped.
- The setting only widens discovery. Approval and protection stay the same.
- A direct child folder without Git becomes a `scratch_clones` Tier 2 proposal
  after the container checks below. Keel never removes it.
- Remote hosts receive the roots as `--worktree-root`, so they need a Keel
  version with that flag.

Keel reads leases only from its own state directory and from the default
`~/.keel`. State files left by any
other tool protect a worktree through the container checks.

### Container folders

A folder can lack its own `.git` entry and still hold other work. Keel scans
it before proposing a scratch folder or removing a `keel-*` temp entry. It
refuses the whole folder in these cases:

| Reason | Found below the folder |
| --- | --- |
| `container_with_nested_repos` | A `.git` file or directory, or a bare repository |
| `container_with_state_files` | A state, lock or lease entry such as `*-state.json`, `*.lock` or `.leases`. Known dependency lockfiles such as `Cargo.lock` do not count |
| `nested_scan_incomplete` | A limit, an unreadable folder or a link to a directory |

Each nested worktree is then classified on its own. Its container is the highest
folder above it that is not a home, workspace, temp or checkout directory. If
the container has unrecognised state or an incomplete scan, a clean worktree
moves to `dirty_or_active` with the `container_not_understood` refusal and a
Tier 2 proposal, even with an approval flag. State files directly inside a
workspace root have the same effect. Keel repeats the scan before removal. The
reclaim script checks temp entries again on open directory descriptors. Build
outputs that contain a repository are also protected, whichever built-in or
configured rule matched them. The same check applies to a cache declared in the
workspace settings. The one exception is a Gradle user home cache, because
Gradle owns the checkouts inside it.

### New Tier 1 detectors

| Category | Targets | Guard |
| --- | --- | --- |
| `regenerable_caches` | npm, pnpm, uv, pip, Cargo registry and Git database, Gradle, Homebrew, pub, and Go build caches at standard macOS and Linux locations, or at the tool's documented environment override | Isolated `--root` scans ignore the environment |
| `orphan_temp` | `keel-*` entries in `$TMPDIR` and `/tmp`, or in each `--tmp-root` | Owned by the scanning user, unchanged for 24 h, not held by a live process, and passes the [container checks](#container-folders) |
| `container_caches` | Container build cache through the engine's `builder prune -f` | Skipped when the engine lacks the command. When no engine answers, coverage is `unknown`, unless the engine is `none` |

### Approval-gated detectors

Each flag requires `--apply --tier safe`. Pending items emit hash-keyed
Tier 2 proposals.

| Category | Flag | Rule |
| --- | --- | --- |
| `build_outputs` | `--approve-build-outputs` | `target/` with `Cargo.toml` or `pom.xml`; `node_modules/` and `.next/` with `package.json`; `.dart_tool/` with `pubspec.yaml`; `build/` with `pubspec.yaml`, Gradle, or CMake files; `.venv/` with `pyproject.toml` or `requirements.txt`; or a marker from the tool itself (see below). Only `idle` outputs are removed. `--idle-days` sets the idle threshold (default 7). A live process inside the project marks it `active` and protected |
| `live_worktrees` `merged_clean` | `--approve-merged-worktrees` | Clean, unlocked, inactive, and merged into the base branch by ancestry, `git cherry`, or a squash patch-id match |
| `live_worktrees` `unmerged_clean` | `--approve-unmerged-worktrees` | Clean, unlocked, and inactive, but not merged |
| `container_caches` volumes | `--approve-docker-volumes` | Dangling container volumes may hold data |
| `container_caches` images | None. Keel never removes an image | Tagged images that are older than the newest image of their repository and that no running or stopped container uses. Sizes include shared layers, so the total is an upper bound. Missing or unreadable engine output makes coverage `unknown` |
| `regenerable_caches` declared by the user | `--approve-declared-caches` | Keel cannot prove that a declared cache is regenerable |

Workspace roots come from `--workspace-root`, then from `roots` in the
[workspace settings](#amendment--shared-catalogues-and-workspace-settings).
When neither names one, Keel uses existing `~/workspace`, `~/projects`, `~/src`, `~/code`, `~/repos`, and
`~/dev` directories. The walk does not follow symlinks and does not descend
into matched build outputs, `.git`, hidden directories, or `node_modules`.

Build outputs need no Git checkout around them. Without a sibling manifest,
Keel accepts a marker that the tool wrote inside the directory:

- A Cargo target directory with any name needs a `CACHEDIR.TAG` with the
  standard signature. It also needs `.rustc_info.json`, or Cargo's tag comment
  with `.cargo-lock`, `debug/` or `release/`. A tag from
  another tool only lists the directory for review.
- `.venv/` and `venv/` need `pyvenv.cfg`. `node_modules/` needs an install
  marker from npm, pnpm or Yarn.

A hidden Cargo target such as `.cargo-target-<name>` is matched where the walk
lists its parent. One inside another hidden directory is not found.

Workspace roots and explicit `--tmp-root` scratch directories also supply
Gradle build outputs. Project `.gradle` requires a sibling Gradle build or
settings script (Groovy or Kotlin). A task-local Gradle home contributes only
`caches/` when it contains `modules-2`, a dotted version, `jars-*` or
`transforms-*`, or the home contains `wrapper/dists`. Discovery skips the
cache contents. Bounded sizing measures each output once. Idle outputs need
`--approve-build-outputs`. Recent outputs stay in Tier 2.

Studio Recover lists the largest build outputs with their path, size and
activity, so the operator can check them before running the approval command.
The list is read-only. An incomplete size reads as "At least". The
`keel_housekeep` MCP tool returns `build_outputs_by_status` with a count, bytes
and `size_complete` for idle, recent, active and unknown outputs, without paths.

The `dirty_or_active` bucket is always protected. It holds worktrees that are
dirty, have untracked or ignored files, are locked, are used by a live process,
check out the base branch, or have uncertain status. The report includes
`head` and `ignored_count`. Even ignored build outputs block worktree removal.
A detached commit must be reachable from a branch, remote-tracking ref or tag.
Active worker and worktree leases protect the leased path, its ancestors
and its descendants. Incomplete lease evidence blocks removal.

`prunable` lists missing worktree directories. For each approved live worktree,
Keel checks registration, HEAD, branch, base, merge classification, lock,
processes, leases and clean status again. A change produces a refusal with
the reason. Keel runs `git worktree remove` without `--force` only if the
approved classification still holds.

`keel inspect --clean` reports the same buckets through the shared
classifier. It no longer marks every live worktree as protected.

## Amendment · Shared catalogues and workspace settings

Cleanup, inspection, marker sync and rendered plans used separate lists of
paths, which disagreed. They now share one definition of each path.

```text
cache rules ──────┐
Keel state dir ───┼─▶ path templates ─┬─▶ keel cleanup (local)
workspace.toml ───┘                   ├─▶ keel inspect (shell and Python probes)
linked worktrees found on the host ───┴─▶ macOS index markers
```

Takeaway: a cache or managed directory is declared once, and every command
sees it.

- A path template lists the documented environment overrides, then the default
  below the home directory. Each probe expands templates on its own host. This
  adds no SSH round trip. A value that names the home directory or one of its
  parents is ignored.
- A hidden directory in the home directory that contains linked Git worktrees
  is a worktree pool. No tool is recognised by name.
- npm and pnpm follow `npm_config_cache`, `pnpm_config_store_dir`,
  `pnpm_config_cache_dir`, their `npm_config_*` forms, `PNPM_HOME` and the XDG
  base directories.
- A directory with a valid `CACHEDIR.TAG` and no matching rule is a Tier 2
  review item. No flag removes it.
- The container engine is `KEEL_CONTAINER_ENGINE`, then `container_engine`,
  then the first of docker, podman and nerdctl that reports its usage. Keel
  skips a resource when the engine has no matching prune command.

### Settings file

`keel cleanup --init-settings` previews a commented
`~/.config/keel/workspace.toml`. Add `--apply` to create it. Keel never replaces
an existing file, and reports an invalid one as an error.

| Key | Effect |
| --- | --- |
| `roots` | Workspace roots for `keel cleanup` and `keel inspect --clean` |
| `managed_dirs` | More managed directories, on local and SSH hosts |
| `exclude_projects` | Project names that `keel projects` leaves out |
| `container_engine` | Engine name or path, or `none` |
| `[[caches]]` | Caches that wait for `--approve-declared-caches` |
| `[[build_rules]]` | Build outputs that wait for `--approve-build-outputs` |

### State directory

The order is `--state-dir` where a command offers it, `KEEL_STATE_DIR`,
`KEEL_HOME`, then `~/.keel`. Both variables name the state directory itself.
Background jobs, worker leases and stop controls still use `~/.keel`. Cleanup
therefore honours leases in both places.
