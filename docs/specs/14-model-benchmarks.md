# 14 · Compare models on engineering work

Status — approved for the offline planner and scorecard on 2026-12-13.
The owner selected “Approve the offline planner and scorecard”.
ADR-0015
covers offline planning and scoring only. No execution authority follows.

## Operator question

Should we use a new model for repairs, reviews, design or recovering a
decision? Which existing skills still help that model?

```text
Versioned case pack → paired plan → separately supplied attempts → scorecard by task
                            ↓                                         ↓
                    order and cost limit                    inspect regressions
```

An operator can compare evidence on one laptop. Only the two outer
operations, planning and scoring, are in scope. The
[worked example](../model-benchmark-example.md) uses invented results.

## Choose the comparison before seeing results

| Question | Hold fixed | Change | Report |
| --- | --- | --- | --- |
| Which model handles this task? | Fixture, prompt, controls, tools, harness, effort policy and resources | Model identity | Model comparison |
| Which setup delivers a better result? | Task, checks, authority, resources and spend ceiling | Model plus harness or effort policy | Configuration comparison |
| Does a skill still earn its cost? | One model and its setup | One optional component | [Within-model comparison](07-isolated-method-experiments.md) |

Use exact provider and model revision identifiers. Treat a floating alias
or unverified effective revision as unconfirmed. A shared effort label
across vendors does not establish equivalent reasoning budgets. Require
a common documented policy or label the result by configuration.

For a model upgrade and a skill change, cross both factors. Compare the
models with the skill off, then with it on. Calculate the skill's gain
within each model before comparing those gains. Four conditions cost
twice as much as one two-arm comparison. Never turn off mandatory controls.
Keep component effects in [Method impact](../method-impact.md).

## Offline contract

1. `keel benchmark plan --suite suite.json --json` reads a versioned
   manifest. Require 1–16 unique case IDs, each with a frozen SHA-256
   digest. A case pins its fixture revision, instructions, context, tools,
   mandatory controls, optional components, resource class, time and token
   limits, hidden checks, scoring rubric and acceptance rule. Keep the
   model-specific pins outside this digest. Reusing a case ID with a new
   digest creates a new comparison.
2. Require two distinct configurations, baseline and challenger. Pin the
   provider, model revision, harness build and effort policy. Include a
   seed, 3–16 paired repetitions per case and a positive per-attempt
   ceiling in integer microdollars. Bind all pins, comparison kind, order,
   budgets and attempt identities to a versioned plan digest. Vary the
   starting side deterministically within each case. Report attempts and
   the checked upper spend bound. Always return `execution_authorized=false`.
3. `keel benchmark score --suite suite.json --results results.json --json`
   recomputes the plan and joins observations by case, repetition and side.
   Require the exact plan digest. Check the observed configuration and
   starting case against their pins. Reject unknown slots, duplicate slots,
   unsupported versions, invalid numbers, overflow and unknown fields.
   Never choose the best retry. Preserve invalid comparisons separately
   from valid task failures.
4. Accept regular local JSON files only. Bound a suite to 64 KiB and
   results to 1 MiB. Limit the join to 512 slots. Use the existing local
   input and secret checks. Emit only identifiers, digests, statuses and
   aggregate metrics. Keep prompts, credentials, paths, code, transcripts
   and grader notes outside the report. On a file read failure, identify
   the suite or results without printing the path or underlying error.
   This applies to both output streams in text and JSON modes.
   Read no installed profile or personal state. No writes, workers,
   model calls, sockets or network.
5. Mark all imported evidence as operator supplied. Pins constrain what
   an operator declares. A matching digest alone cannot verify isolation,
   model identity or the fairness of a grade. Label synthetic examples
   separately. Target under 100 ms and 32 MiB peak resident memory per
   command on the example. Measure both including startup.

## Scoring and presentation

For each planned attempt, distinguish acceptance, rejection, a critical
failure, timeout, infrastructure error and absent evidence. Record total
time, first useful reply when observed, and actual cost when known.
A greeting is not a useful reply. Each case defines the first checkable
piece of work in advance. Keep that time separate from first message,
queue time and hook overlap. For the retired-selector example, measure
from attempt start until the response first correctly cites decision 2
at revision C. Freeze this event in the task shared by both plans.
Omit the time if the citation is unobserved. A citation alone does
not satisfy the full rubric.

- **Reliability** is accepted attempts divided by all planned attempts
  per side. Preserve the denominator for timeouts, unknown identities
  and missing records. Report critical failures separately.
- **Paired quality** compares valid grades only. Show challenger wins,
  baseline wins, both accepted, both rejected and inconclusive pairs.
  Missing or mismatched evidence, timeout and infrastructure errors
  produce an inconclusive pair. A valid rejection is a grade.
- **Cost per acceptance** divides the sum of all observed attempt costs,
  including failures, by accepted attempts. Show unknown if any cost
  is unavailable or no attempt was accepted. Flag an exceeded ceiling.
- **Speed** shows sample counts and median time to a useful reply and
  completion for comparable successful pairs. Include timeouts and the
  worst observed duration separately. Avoid tail claims from tiny samples.

Display the case breakdown before the overall numbers. Give each case
the same number of repetitions. Never treat repeated attempts as new
independent tasks. Flag any case with fewer accepted results and every
critical failure. Do not prescribe a winner, edit a profile or trigger
routing. Before a future adoption decision, declare a minimum useful
gain, allowed regressions and sample plan. Require blinded grading,
independent held-out cases, a check for critical failures and human review.

## Future Studio and execution boundaries

In **Method → Benchmarks**, start with a task selector and two pinned
configurations. Show the number of cases, planned attempts, maximum cost
and evidence source. Let an operator open a case to inspect failures,
unknowns and the frozen checks. Show labels alongside color. Keep an
empty scorecard distinct from a measured zero. No new polling or hook.

Any future runner must meet [spec 07](07-isolated-method-experiments.md)
for isolation, hidden grading, cancellation and spending. Start each
attempt with identical clean state. Escrow the pair budget before launch.
Do not expose private fixtures to a provider without separate authority.
Keep held-out checks outside the worker's write boundary. Changing a
model, fixture, scorer or budget invalidates any future run grant.

## Acceptance and rollback

- Exercise a reproducible plan, reversed order, digest changes, bounded
  inputs and arithmetic overflow. Verify the existing experiment plan
  remains byte-compatible.
- Replay [the example](../model-benchmark-example.md) and simulate
  missing, repeated, misidentified and unpriced attempts. Verify the
  scorecard flags the review regression and an incomplete pair.
- Use an empty home and unavailable provider binaries. Confirm the two
  operations leave the input directories unchanged and refuse execution.
- The offline commands create no persistent state. Withdrawing them
  leaves existing evidence files and the component planner untouched.
