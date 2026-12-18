# Spec 41: Bounded Paired Ablation and Benchmark Runner

- **Linked ADR:** ADR-0042
- **Status:** Implemented
- **Approved:** 2026-12-17

## Problem

Keel already detects unused/dormant skills (`backpass.rs`), captures failing
traces into frozen eval cases (`ratchet.rs`), plans randomized `off` vs `on`
paired comparisons (`experiment.rs` / `benchmark.rs`), scores supplied
`results.json`, and turns scored evidence into reversible change proposals
(`proposals.rs`).

What is missing is the **bounded execution runner** between `plan` and `score`.
Without it, testing whether a skill, rule, hook, or orchestration step still
beats a bare baseline on a newer model requires tedious manual runs — making it
hard to apply the Bitter Lesson and trim scaffolding that models no longer
need.

## Goals

1. Let an operator run a paired **ablation** (`skill/rule OFF` vs `ON`) or
   **model comparison** (`baseline` vs `challenger`) against frozen cases with
   one explicit command (`--apply` after dry-run preview) or a Tier 3 Studio
   action.
2. Guarantee strict isolation between arms so ambient skills, rules, caches, or
   session state never leak into the `off` arm.
3. Score every attempt with a deterministic verifier command, emit an attested
   `results.json` directly readable by `keel benchmark score` and Studio
   **Method → Experiments**, and surface trim/retirement proposals when a
   component shows no measurable win.

## Requirements

### 1. Case & Verifier Contract

Extend the frozen case descriptor (max `64 KiB`, secret-scanned via
`local_file::reject_secrets`) to bind:

- `repo_ref`: local Git repository path + pinned commit SHA (read-only base; no
  network fetch during runs).
- `prompt`: bounded task goal (`<= 4000` chars).
- `verifier`: allowlisted argv array (never `sh -c` arbitrary shell strings)
  run inside the attempt's worktree after the agent finishes, with a hard
  timeout (default `120s`, max `600s`).
- `max_attempt_seconds`: hard wall-clock ceiling per agent attempt (default
  `300s`, max `1800s`).
- `max_microdollars_per_attempt`: carried from `experiment.rs` / `benchmark.rs`
  with hard stop on cumulative ceiling breach.

### 2. Arm Isolation (Zero Ambient Leakage)

For every attempt in a randomized `off` / `on` pair:

1. Create a detached temporary Git worktree at the pinned `repo_ref` commit.
2. Create an isolated temporary `HOME` and `XDG_CONFIG_HOME` (plus
   harness-specific config dirs: `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, etc.).
3. Materialize **only** the arm's pinned required + active optional components
   (verified by SHA-256) into the isolated config dir:
   - **`off` arm:** required controls only (target skill/rule/hook strictly
     absent).
   - **`on` arm:** required controls + the single varied component.
4. Strip unrelated session/cache env vars; never mutate the operator's working
   checkout or real `~/.config`.
5. Clean up temporary worktrees and isolated homes after capturing artifacts,
   retaining only the redacted summary receipt and verifier exit status.

### 3. Admission, Budgets & Guardrails

- **Dry-run by default:** `keel experiment run --case <file>` previews the
  randomized pair order, isolated paths, ceilings, and verifier argv without
  spawning workers. Execution requires explicit `--apply` (or Studio Tier 3
  `confirm` action `experiment.run`).
- **Governor gate:** Re-check `keel governor` admission before every attempt;
  pause or refuse on `RED` / `unknown` readiness (Specs 15 and 20) and obey the
  global kill switch (`control.json`).
- **Fail-closed timeouts & bounded reads:** Kill timed-out attempts cleanly via
  process group reaping (`reaper.rs`) and cap captured stdout/stderr logs.
- **Zero secrets in receipts:** Redact all captured previews through
  `jobs::redact` and `local_file::reject_secrets`.

### 4. Attested Scoring & Pruning Loop

1. Write `results.json` stamped with `plan_sha256`, per-pair arm order,
   deterministic pass/fail, wall-clock duration, retry/tool counts (when
   reported), and any failure classification (`timeout`, `governor_held`,
   `verifier_failed`, `agent_error`).
2. Automatically invoke `benchmark::score` (or paired `experiment::score`) to
   compute the win/tie/loss summary and `L0` line-cost tradeoff.
3. Surface the scored card in Studio **Method → Experiments** showing:
   - Pass rate delta (`ON` vs `OFF`)
   - Median duration & retry delta
   - Startup `L0` lines saved if removed
   - One-click **Propose retirement** / **Keep** action feeding `proposals.rs`
     (never auto-deleting any skill or rule).

## Explicit Non-Goals

- Unrestricted shell execution or unpinned `latest` models.
- Silent auto-deletion of skills, hooks, or rules without owner approval.
- Multi-host distributed trial scheduling in Phase 1 (local loopback host
  first; remote workers may follow in a later spec).

## Verification plan

- Offline deterministic Rust tests using stubbed agent binaries proving:
  - `off` arm cannot see ambient host skills or the varied skill;
  - `on` arm sees the exact SHA-256-verified component;
  - `plan_sha256` tampering, `RED` governor state, kill-switch activation, and
    timeout breaches fail closed;
  - `results.json` round-trips cleanly into `keel benchmark score` and Studio
    **Method → Experiments** with zero leaked secrets.
