# 07 · Isolated method experiments

Status — Implemented

Only the offline planner shipped under ADR-0008. On 2026-12-12 the owner chose
“Approve offline planning only”. [Spec 41](41-paired-ablation-and-benchmark-runner.md)
covers the separate runner. This approval does not authorize experiments.
The [current inspector](../method-impact.md) reads operator-supplied results.
This extends [spec 06](06-skill-evidence-and-public-release.md).

## Question

Does one optional skill, hook, rule, tool or workflow improve an outcome
enough to justify the time and tokens it adds for a given model?

```text
Frozen case → preview and admission → isolated off/on pair → blind checks
                                      ↓                      ↓
                              execution receipts → Method impact
```

Every reported gain must be traceable to comparable attempts and a frozen
acceptance rule. A missing run counts against reliability.

## Proposed interface

| Operation | Contract |
|---|---|
| `keel experiment plan --case case.json --json` | Read a local case. Print the exact change, isolation requirements, run order, upper cost bound and plan digest. No writes, secret access, model calls or network. |
| `keel experiment run --plan plan.json --apply` | Require explicit execution authority for that digest and budget. Recheck all inputs before admission. A changed digest requires a new plan. |
| `keel experiment report --run ID --json` | Recompute results offline from immutable attempts. A reviewable export feeds Method impact. Never modify an installed profile. |

## Offline planning contract

Read a regular local JSON file of at most 64 KiB. Reject unknown fields.
Use a frozen case digest covering the task, fixture, prompt, tools, harness,
model revision, effort, resource class, checks and scoring criteria below.
Require independent lists of mandatory and optional component identifiers
with pinned SHA-256 values. Select one optional identifier, reject overlaps
and derive both arms from these lists. Hold the mandatory set fixed. Treat
declared pins as inputs. A planner cannot attest to actual runtime identity,
transitive configuration or isolation.

Plan 3 to 64 pairs with seeded order and a positive integer per-attempt cost
ceiling in microdollars. Reject overflow. Include all pins, ordering, resource
requirements and costs in a versioned digest. Return JSON on stdout. Target
under 100 ms and 32 MiB peak memory for the synthetic example on the host.
Never load a profile, start workers or write a plan file.

## Freeze and vary

1. Pin the task ID, fixture revision and digest, prompt, harness build, tools,
   policy digest, model revision, effort, resource class, checks, rubric and
   scoring version. Record a seed and randomise arm order inside each pair.
   Run at least three pairs for a pilot. Declare the primary outcome, material
   improvement and allowable regressions before launch.
2. For removal, derive off from the full profile by excluding one optional
   component. For addition, derive on from the minimal permitted profile.
   Both keep identical required controls. Verify the resolved diff, including
   transitive configuration. Reject undeclared changes.
3. A whole-profile comparison measures combined effect. Follow up with
   individual removals before attributing a gain. For migration, repeat the
   same pairs on each model. Compare within-model changes before comparing
   models. Never mix model revisions in one estimate.

## Isolation and admission

- Start each arm with a fresh disposable workspace, home, agent session,
  memory and cache from the same immutable fixture. No personal files,
  credential stores, host sockets, shared writable volumes or live project
  remotes. Deny network by default. A separately authorised broker may
  relay only the approved inference request with a scoped budget.
- The adapter must attest to the effective boundary before launch. Refuse
  an unsupported host. A worktree, demo repository or renamed home alone
  cannot isolate a process. Keep the scorer and hidden checks outside the
  worker's write boundary.
- Require positive caps on pairs, total attempts, tokens, elapsed time,
  memory, storage and provider spend. Default to one arm at a time.
  Reserve both arms before starting a pair. Account for failed attempts.
  Use existing admission and quota checks. Stop on cancellation, uncertain
  spend or exhausted budget. No implicit retries or fallback model.
- Seal receipts before releasing experiment-owned resources. On interruption
  retain the failed attempt and reconcile leases before resuming. Never
  remove operator data. Report cleanup failures explicitly.

## Evidence and scoring

Use a versioned run manifest with a case digest, plan digest and ordered
attempt IDs. Record each arm's effective model, effort, harness, activation
evidence, component digest, starting tree digest, final status, elapsed and
first-response milliseconds, token counts, cost, tool calls, corrections
and check results. Confirm positive activation and observed exclusion using
an instrumented harness. Configuration intent alone is insufficient.

Measure enqueue, turn start and first visible reply on one monotonic clock.
Report queue wait separately from time to first reply after dispatch. Keep
per-attempt spans for inference, retries and hooks, including dependencies
and whether each span blocked the reply. Clip spans at the first reply and
count overlapping intervals once. Label unexplained time unattributed.
If only overlap is known, leave blocking time unknown. Never subtract
independently computed percentiles to estimate a component's contribution.

For example, a turn queued for 500 ms followed by a 300 ms model call
with a concurrent 100 ms hook finishes in 800 ms. A check must reject
a 900 ms total or a claim of 100 ms added delay based on overlap alone.

Grade outputs against the same hidden tests or a blinded rubric. Keep valid
task failures as failures. Mark a pair inconclusive on missing telemetry,
identity mismatch, infrastructure failure or unknown activation. Report
attempted, completed, comparable and inconclusive counts with reasons.
Reject duplicate IDs. Keep prompts, transcripts, paths and credentials out
of exported records.

For comparable pairs show off/on passes, wins, losses, ties, paired time and
token differences, cost per accepted task and worst run. A zero success
denominator yields unavailable cost per success. Show uncertainty and case
breakdowns. Three pairs are exploratory. A tie cannot establish equivalence.
The existing trial array is a presentation projection. Keep full evidence
separate and distinguish operator entries from verified runner receipts.

## Delivery and acceptance

1. **Offline planner.** Synthetic fixtures prove repeatable order, one declared
   change, digest invalidation, denied guard removal and zero launch on preview.
2. **Isolation adapter.** Prove disposable state and refusal on missing
   containment. Test wrong model, unobserved activation, timeout, exhausted
   budget, interruption and cleanup failure. Prove the host profile is unchanged.
3. **Scorer and Studio.** Replay known wins, losses, ties, duplicates and
   incomplete pairs. Check counts, redaction, model filters and evidence
   provenance from receipt through Studio. No automatic retirement.
4. **Opt-in pilot.** After approval, run one frozen spec 06 case against one
   optional skill. Repeat for a hook. Publish reviewed aggregate evidence and
   record the decision separately. No scheduled model calls on upgrade.

The runner adds no prompt-time work. Before adapter implementation, set and
benchmark per-platform planning and execution budgets against a pinned fixture.
