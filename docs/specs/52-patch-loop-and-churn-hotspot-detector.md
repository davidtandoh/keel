# Spec 52: Patch-Loop and Churn Hotspot Detector

- **Linked ADR:** ADR-0053
- **Status:** Approved (Approved: 2026-12-22, by the owner)
- **Target:** after the January v1 and beta scope

Approved on 2026-12-22 by the owner. Implementation has not started.

## At a glance

A worker can stay busy for hours while it patches the same few lines. Keel
should show that pattern with evidence, and show when several workers hit the
same part of the code.

```text
git + diffs ────┐
transcripts ────┤                 ┌─▶ task class ──┐
trace spans ────┼─▶ event ledger ─┤                ├─▶ one report ─▶ CLI, MCP,
check results ──┤   + coverage    └─▶ hotspots ────┘                Studio, governor
worker state ───┘                                        │
                                                         ▼
                              observe ─▶ nudge ─▶ ask ─▶ pause (policy only)
```

Takeaway: deterministic rules turn observed events into one report. A human
decides anything stronger than a nudge.

## Problem

Consider a worker that must fix a failing date parser test. It edits
`src/parse/date.rs`, runs the test and gets the same failure. It adds a special
case, removes it, then adds it again. Two hours later the test still fails.
Every signal Keel shows today looks healthy: the process is alive, tools run
and the diff changes.

Three gaps cause this:

1. **Labels hide content.** The `loop_fingerprint` from
   [Spec 32](32-generic-trace-backends-and-local-stories.md) compares tool
   labels, failure state and error signatures inside one trace. It does not
   know which lines changed or whether a check moved from fail to pass.
2. **Restarts hide history.** The milestone loop escalates after three failed
   attempts. A new session or a worker outside that loop starts from zero.
3. **Single workers hide causes.** Three workers that struggle in one module
   may share a design problem. No view joins their loops with Git churn.

A naive counter would make this worse. Test-driven development (TDD) and review
fixes also edit the same file many times. The detector must separate them from
thrash, or operators will ignore it.

## Goals and non-goals

Goals:

- Classify each observed task segment with a deterministic, replayable rule.
- Rank churn hotspots and join them with patch loops across workers.
- Serve one versioned report to every surface.
- Turn human-confirmed cases into regression evaluation proposals.

Non-goals:

- No model call, embedding or learned classifier in the detector.
- No automatic revert, reset, kill, branch deletion or code edit.
- No ranking or scoring of people. Commit authors are never read.
- No claim that a hotspot proves a design fault.
- No change to the resource rules behind the governor's `GREEN`, `YELLOW` and
  `RED` states.

## Terms

| Term | Meaning |
| --- | --- |
| Task | One deliverable with a stable ID. Retries and restarts share the ID. Without an ID, Keel uses the session and marks `task_link: session_only`. |
| Edit episode | All edits to a task between two consecutive check results. Ten saves before one test run are one episode. |
| Region | A repository, a relative path and a hunk anchor. The anchor is a digest of the enclosing context, so it survives line shifts. |
| Check | A test, build, lint or CI job with a stable `check_key`. |
| Failure signature | A digest of normalized failure text. |
| Progress event | Observed evidence that the task moved forward. See [Progress](#progress). |
| Segment | Events since the task's latest progress event or new review round, limited to 24 hours. |
| Module | The parent directory of a file, or a component path from the project catalog. |

## Data sources

Each source is optional and read-only. An adapter maps it to the same event
shape. No rule depends on one vendor, harness or repository layout.

| Source | Supplies | Existing owner |
| --- | --- | --- |
| Git history | Commits, touched files, line counts | Bounded Git calls in the worktree and project modules |
| Worktree and working-tree diffs | Uncommitted hunks, region states | Worktree module |
| Harness session transcripts | Edit calls, command results, turns | Local trace reader |
| OpenTelemetry spans | Tool calls, errors, duration, token usage | Trace reader |
| Any configured trace backend, such as MLflow | The same spans from remote storage | Trace backend registry in [Spec 32](32-generic-trace-backends-and-local-stories.md) |
| Test and continuous integration (CI) results | `check_key`, pass or fail, commit | Job receipts and CI probe |
| Worker lifecycle and receipts | Starts, stops, restarts | Lifecycle states in [Spec 40](40-agent-os-oversight.md) |

The trace projection does not expose token counts today. Delivery phase 1 must
add normalized usage fields. [Spec 53](53-on-demand-context-and-context-efficiency.md)
uses the same fields, so only one of the two specs adds them.

Duplicate observations are common: one test run can appear in a transcript, a
span and a receipt. Keel merges them by tool-call or receipt ID. If no shared
ID exists, it counts only the highest-precedence source: receipt, then span,
then transcript.

## Metrics

All arithmetic uses integers. Events sort by observed time, then source, then
event ID. The caller supplies `as_of`; the pure classifier never reads a clock.

### Progress

A progress event is one of these observations:

1. A check passes for the first time in the task, or passes again after a
   failure. A return to green counts once per distinct tree state.
2. The set of failing `check_key` values shrinks below its smallest size so
   far, over the same or a larger set of executed checks.
3. An independent verifier or reviewer accepts an increment.

These do not count as progress: a commit, a larger diff, a new error message, a
skipped or deleted check, or an agent's claim of completion. A new failure is
recorded as `movement`. Movement explains a segment but does not reset it.

### Signals

| Signal | Definition within one segment | Default | Points |
| --- | --- | --- | --- |
| `repeat_edit` | Distinct edit episodes that touch the same region | `4` | 2 |
| `repeat_failure` | Results with the same `check_key` and a matching failure signature | `3` | 3 |
| `oscillation` | Returns of one region to an earlier content state after a different state (`A → B → A` is one return) | `2` | 3 |
| `restart_same_module` | Restarts of the same task whose edits touch the same module | `3` | 2 |
| `burn` | Turns, tokens or active minutes since the segment began. Any one limit is enough | `20` turns, `200000` tokens or `30` minutes | 1 |

A signal at twice its default adds one point, except `burn`. Each signal
contributes once per segment.

Failure signatures reuse the existing normalization: lower case, digits and
whitespace removed, bounded length. Equal signatures match.

If failure text is available locally, Keel also accepts near-identical
failures. It splits the bounded, lower-case text into words, masks digits and
compares each failure with the first one for that check in the segment. They
match when the shared words are at least 90% of all distinct words (Jaccard
similarity). Integer cross-multiplication avoids rounding. If a backend supplies
only a digest, Keel requires equality.

Active minutes exclude gaps longer than five minutes and time in the
`waiting` or `needs_captain` state. An overnight wait is not burn.

An existing `loop_fingerprint` appears as corroborating evidence. It adds no
points, because it comes from the same spans.

### Why these defaults

| Default | Rationale |
| --- | --- |
| 4 edit episodes | Red, green and refactor use up to three episodes on one region. |
| 3 matching failures | Matches the three-attempt limit in the milestone loop. |
| 2 returns | One return is an ordinary, deliberate undo. |
| 3 restarts | One restart is recovery. Two can follow a host fault. |
| Burn limits | Placeholders for an unusually long silent stretch. They cannot classify a task as thrash alone. |

These are starting values, not measured optima.

### Configuration

```yaml
patch_loops:
  enabled: false
  max_intervention: observe     # observe | nudge | ask | pause
  segment_hours: 24
  thresholds:
    repeat_edit: 4
    repeat_failure: 3
    oscillation: 2
    restart_same_module: 3
    burn: { turns: 20, tokens: 200000, active_minutes: 30 }
  hotspots: { window_days: 7, top: 5, min_commits: 4 }
```

Per-project overrides use the same keys. Every report records the effective
values and their digest.

### Calibration

1. Run in `observe` mode for at least 14 days.
2. Label a sample of segments as `thrash`, `legitimate` or `unclear`. Include
   segments that the detector did not flag, or recall stays unknown.
3. Split the labels by task into tuning and holdout sets.
4. Replay candidate thresholds on the tuning set with
   `keel patch-loops replay`.
5. Report precision, recall and counts once on the holdout set.
6. Submit a threshold change as a reviewed proposal. Keel never tunes itself.

Do not tune against the golden fixtures.

## Classification

Rules apply in this order:

1. If edits or checks are not fully observed, the class is `watch` at three or
   more points and `unknown` below three. It is never `iterating` or
   `suspected_thrash`.
2. At five or more points from two or more signals, the class is
   `suspected_thrash`. At least one signal must not be `burn`.
3. At three or more points, the class is `watch`.
4. Otherwise the class is `iterating`.

`confirmed_thrash` is a separate human label. The classifier never emits it.

### Separate iteration from thrash

| Pattern | What Keel observes | Result |
| --- | --- | --- |
| TDD | A new check fails once, then passes | The pass starts a new segment. `iterating` |
| Refactor under green tests | Many edits, checks stay green | `repeat_edit` at double strength plus `burn` gives 4 points. `watch` at most |
| Review fixes | A new review round with a new finding ID | Each round starts a new segment. `iterating` |
| Repeated review finding | The same finding ID returns in three rounds | Treated as a matching failure that carries across rounds |
| External outage | The same command fails six times without edits | At most `repeat_failure` at double strength plus `burn`: 5 points. Flagged, with `no_edits` in the explanation |
| Patch loop | Four edit episodes, three matching failures | 2 + 3 = 5 points. `suspected_thrash` |
| Oscillation | Two returns plus four edit episodes | 3 + 2 = 5 points. `suspected_thrash` |

The outage row is deliberate. The worker is stuck even though its code may be
right, and the evidence must say which case applies.

### Evidence and coverage

Each source reports `observed`, `partial`, `missing` or `stale`, with a reason
and time range. The report follows these rules:

- A missing count is `null`, never `0`.
- A truncated scan is `partial`. It states the limit that it reached.
- An unreachable host yields `unknown` tasks. It never yields healthy ones.
- Totals show classified and unknown tasks side by side.
- Each signal links to its event IDs. A class without linked evidence is
  invalid.

## Churn hotspots

For each repository, Keel reads the default branch over a rolling 7-day window
ending at `as_of`.

1. Count distinct non-merge commits per file, and lines added plus deleted.
2. Follow detected renames. Skip binary, vendored, generated and lock files.
   Read generated and vendored markers from Git attributes where present.
3. Set aside commits that touch more than 100 files. Report how many.
4. Drop files with fewer than four commits.
5. Rank by commits, then changed lines, then path. Keep the top 5.

Uncommitted work appears in the patch-loop section, not in this ranking.

### Point at likely causes

A hotspot becomes an `architecture_candidate` when at least two distinct tasks
have a `suspected_thrash` segment in the same module during the window. Keel
adds a hint only when its rule matches:

| Hint | Rule |
| --- | --- |
| `shared_contract` | The file changes with one specific other file in at least half of its commits |
| `coupled_check` | The same `check_key` fails in at least two of the tasks |
| `contention` | Predicted worktree conflicts name the same file |

The report calls each hint a hypothesis. It shows the counts and suggests a
structural review. A hotspot without loops stays a plain hotspot, because active
feature work also causes churn.

## One shared report

Schema: `keel.patch-loops.report.v1`.

```json
{
  "schema": "keel.patch-loops.report.v1",
  "as_of": "2030-01-08T12:00:00Z",
  "config_sha256": "<digest>",
  "input_sha256": "<digest>",
  "coverage": { "edits": "observed", "checks": "observed", "usage": "missing" },
  "totals": { "iterating": 6, "watch": 1, "suspected_thrash": 1, "unknown": 2 },
  "tasks": [{
    "task_id": "task-17",
    "class": "suspected_thrash",
    "points": 5,
    "signals": [
      { "id": "repeat_edit", "count": 4, "threshold": 4, "evidence": ["ev-12"] },
      { "id": "repeat_failure", "count": 3, "threshold": 3, "evidence": ["ev-15"] },
      { "id": "burn", "count": null, "reason": "usage_missing" }
    ],
    "module": "src/parse",
    "intervention": { "eligible": "ask", "taken": "none" }
  }],
  "hotspots": []
}
```

Every surface renders this object without recomputing a value.

| Surface | Proposed behaviour |
| --- | --- |
| CLI | `keel patch-loops [--project NAME] [--as-of TIME] [--json]` and `keel patch-loops replay --input FILE` |
| MCP | `keel_patch_loops` in the Read band. Bounded, redacted, no writes |
| Studio | `GET /api/patch-loops`. A badge and evidence list in Workers, a link to the Tracing story and a hotspot card in Projects |
| Governor | A separate `patch_loop_advisory` field beside the admission result. It never changes the resource state or `allow_background_spawns` |

## Intervention ladder

Each step needs its own opt-in. `max_intervention` sets the highest permitted
step and defaults to `observe`.

| Step | Trigger | Action | Limits |
| --- | --- | --- | --- |
| 1. Observe | Any class | Show the report | No contact with the worker |
| 2. Nudge | `suspected_thrash` | Send the worker its own evidence and ask for a new hypothesis | One per segment, 30-minute cooldown, supported channels only |
| 3. Ask | Still `suspected_thrash` after five turns or 15 active minutes, or no nudge channel | Add one item to the decision queue behind "Needs you" | One open item per task |
| 4. Pause | Human confirmation, or an explicit project policy that names this action | Stop at the next turn boundary and keep all state | Reversible, receipted |

A nudge states facts, for example: "This region changed in four edit rounds.
`date_roundtrip` failed three times with the same signature. State the
assumption you are testing before the next edit." It quotes no tool output, so
hostile text in a log cannot reach the worker through Keel.

The decision item offers: keep going, change approach, take over, pause, or mark
as legitimate. Keep going and mark as legitimate suppress further prompts for
that segment.

Pause is a Tier 3 `confirm` action under
[Spec 39](39-human-action-tiers-and-studio-actions.md). A project policy can
pre-authorize it, but only for `suspected_thrash` with full coverage. Pause
never signals a process group, changes a worktree or releases a lease. If a
harness has no safe pause, the action is unavailable. `unknown` and `watch` can
never trigger steps 2 to 4.

The global emergency stop still takes precedence. Alerts outside Keel can use
the channels in [Spec 46](46-notifications-v1.md), but a new notification kind
needs an amendment to that spec.

## Feed regression evaluations

1. A human marks a segment `confirmed_thrash` and optionally names the cause.
2. Keel offers the existing `retro.pin_trace` preview from
   [Spec 33](33-retro-vocabulary-pin-to-eval-and-skill-attribution.md). It
   stores digests and labels, not the story.
3. The operator can add a frozen repository state and verifier. The case can
   then run in the [paired runner](41-paired-ablation-and-benchmark-runner.md).
4. A rule, skill or structural fix enters the existing proposal queue with that
   evidence. Changes to configuration follow
   [Spec 19](19-benchmark-change-proposals.md).

Each step proposes. None edits a harness, skill, threshold or codebase. Cases
marked `legitimate` are equally useful as false-positive fixtures.

## Privacy and retention

- Store event IDs, digests, counts, check labels and repository-relative paths.
  Do not store prompts, diff text, failure text or absolute paths.
- Read diff and failure text in memory only, within existing byte limits.
- Key region and path digests with a random per-installation secret. Plain
  digests of short paths can be guessed. Replay fixtures use a fixed test key.
- Show relative paths in the local CLI and Studio. Redact them to module labels
  or keyed digests in MCP output and exports by default.
- Pass every label through the existing redaction and secret checks.
- Keep derived events for 14 days and reports for 30 days. Both are
  configurable. Pinned cases follow Retro retention.
- Provide a previewed purge of detector state. It never touches Git history,
  transcripts or a trace backend.

## Delivery phases

| Phase | Deliverable | Exit gate |
| --- | --- | --- |
| 0 | Golden fixtures, event schema and pure classifier | Golden and replay criteria pass offline |
| 1 | Local adapters, usage fields, CLI report | Coverage and overhead criteria pass |
| 2 | Hotspots, join, MCP, Studio and governor advisory | Surface parity passes |
| 3 | Nudge and ask | Field gate passes and the owner approves |
| 4 | Pause policy and Retro proposals | Separate owner approval |

The field gate needs at least 100 human-labelled legitimate segments from
`observe` mode, with at most five classified `suspected_thrash`. Report the
interval and the sampling method with the result.

## Acceptance criteria

### Golden fixtures

Ship 80 synthetic, labelled event traces with no real project data. Use
independent authors for labels and rules where possible.

| Group | Cases | Expected class |
| --- | --- | --- |
| True patch loops, including restarts | 16 | `suspected_thrash` |
| Oscillating diffs | 12 | `suspected_thrash` |
| Legitimate TDD | 16 | `iterating` |
| Legitimate review rounds | 16 | `iterating` |
| Missing, partial or stale data | 12 | `unknown`, or `watch` with a coverage reason |
| Edge cases: refactor, long wait, flaky check, bulk rename | 8 | Not `suspected_thrash` |

1. **AC-1 Precision.** Precision for `suspected_thrash` is at least 0.95 over
   all 80 cases.
2. **AC-2 Recall.** Recall is at least 0.85 over the 28 positive cases, and at
   least 0.80 in each positive group.
3. **AC-3 False positives.** None of the 32 legitimate TDD and review cases is
   `suspected_thrash`. At most two are `watch`.
4. **AC-4 Honesty.** None of the 12 missing-data cases is `iterating` or
   `suspected_thrash`. Every missing count is `null` with a reason.

### Behaviour

5. **AC-5 Determinism.** One hundred replays, with shuffled input order and
   different time zones, produce byte-identical reports. Duplicate events do
   not change a count.
6. **AC-6 Boundaries.** Each signal has fixtures at one below, at, and at twice
   its threshold.
7. **AC-7 Hotspots.** A synthetic repository proves window edges, renames,
   exclusions, bulk commits, ties and the two-task join.
8. **AC-8 Parity.** CLI, MCP and Studio show the same totals, classes and
   caveats for one fixture after documented redaction.
9. **AC-9 Governor isolation.** Admission output is unchanged by any detector
   result, except for the advisory field.
10. **AC-10 Safety.** Tests prove that `unknown` and `watch` trigger no contact,
    that no path reverts or deletes work, and that pause fails closed without
    policy or confirmation.
11. **AC-11 Privacy.** Seeded secrets, prompts and absolute paths appear in no
    ledger, report, nudge or export.
12. **AC-12 Overhead.** On a pinned reference machine, classification of 10,000
    events takes at most 100 ms at p95 and adds at most 32 MiB of peak memory.
    A hotspot scan stops at 5,000 commits or 2 seconds and then reports
    `partial`. The detector makes no model call and adds no work to a prompt or
    tool call.

Synthetic results prove the rules. They do not prove field accuracy. Publish
the two results separately.

## Risks and open questions

| Question for the owner | Recommended default |
| --- | --- |
| Should `observe` be on by default after phase 2? | No. Decide from the pilot. |
| May MCP callers see relative paths? | Module labels only, with a per-project opt-in. |
| Which harness first supports nudges? | The one with a documented, receipted input channel. |

Known risks:

- Check keys can change when tests are renamed, and hunk anchors can break in
  large refactors. Both must lead to a missed signal or `unknown`, not to a
  false accusation.
- A weakened test can pass and look like progress. The report lists edits to
  check files beside progress events, but cannot judge their intent.
- Eighty fixtures cannot cover every workflow. The field gate remains necessary.
