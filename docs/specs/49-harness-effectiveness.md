# 49 · Harness effectiveness and workflow productivity

Status — Approved (Approved: 2026-12-22, by the owner)

> Renumbered from the original Spec 44 / ADR-0045 proposal
> in #259. Governing decision — ADR-0050.
> The owner locked these defaults for the tasks below:
>
> - Attention tracking is off by default. The operator starts and stops it
>   manually, with an optional end-of-task confirmation.
> - Attention is never inferred. Hide the headline rate when attention coverage
>   is missing.
> - Each experiment declares its own quality and cost gates, with a floor of
>   about 5 tasks per arm. Meeting the floor does not by itself make the
>   evidence sufficient.
> - The operator assigns difficulty before the work starts. This is the
>   "preassigned difficulty" in task 1.

## Decision this should support

When a skill, rule, hook, tool or orchestration step changes, can an operator tell whether comparable work now takes less human attention without sacrificing quality? Surface an improvement, a regression, a trade-off or insufficient evidence. Show the observations behind each verdict.

A Rust skill might reduce retries while doubling review time. A faster first response in that case is weak grounds for keeping it. Show the additional review burden, check whether defects fell, and offer to test the skill on the same frozen tasks.

## Scope and evidence

Reuse the [experiment protocol](07-isolated-method-experiments.md), [paired runner](41-paired-ablation-and-benchmark-runner.md), [Retro cases](33-retro-vocabulary-pin-to-eval-and-skill-attribution.md) and [change proposals](19-benchmark-change-proposals.md). The workflow report works offline without a new runner, a live provider or a resource manifest. Where available, link worker receipts by attempt ID.

Keep two evidence streams visible. Real work reveals burden and associations. Randomized paired runs can isolate a component's effect on measured benchmark outcomes. A benchmark with no human reviewers cannot establish human time saved. For that claim, collect attention in a comparable randomized workflow study, balance reviewer and task order, blind labels where feasible and report uncertainty.

## Ordered implementation tasks

Complete each check before starting the next task. Record the fixture and test result against the task number in the implementation PR.

1. **Define the unit of work.** Use one stable task ID for one predeclared deliverable and acceptance rule. Link retries, parallel workers, handoffs and follow-up fixes to it. Capture project, task class, preassigned difficulty, model version, adapter, effective harness digest, observed component activation, timestamps, verification evidence and terminal state. Keep unknown activation distinct from off. Use versioned local events with unique IDs and replay-safe ingestion.
   **Check** — Replay two workers, a retry and a handoff twice. Count one task, all distinct attempts and at most one verified outcome. An agent's completion claim alone earns no credit.

2. **Measure the operator's work.** Make attention tracking opt-in. Allow explicit start, pause, stop and retrospective correction for setup, supervision, review, intervention and rework. Show a lightweight end-of-task confirmation. Track intervention counts separately. An approval click, open tab or waiting worker gives no reliable duration. Keep estimates separate. Reject invalid intervals and mark gaps unknown. Union overlapping intervals per operator across tasks, then sum across people. Attribute shared minutes only once or leave them unallocated. Store opaque IDs and durations locally with configurable expiry and deletion. Exclude prompts, keystrokes, screen capture and raw paths.
   **Check** — Ten minutes of review overlapping five minutes of supervision by two minutes totals thirteen minutes. An unattended overnight run adds no inferred attention. Disabled capture still permits outcome reporting.

3. **Compute the baseline.** Freeze a cohort of tasks started in a selected window, a reporting cutoff and a follow-up period for defects. Count distinct tasks independently verified against their original criteria and still passing at cutoff. Reopened tasks lose credit until reverified. Divide by confirmed human hours across the cohort, including effort on failed and abandoned work. Report open tasks and incomplete follow-up explicitly. With missing attention coverage, zero hours or unresolved attribution, suppress the headline rate and show coverage and reasons. Never extrapolate missing minutes.
   **Check** — Three accepted tasks, one failed task and two confirmed hours across all four give 1.5 verified outcomes per human hour. Reopen one and the rate becomes 1.0. Remove one task's attention evidence and the rate becomes unavailable.

4. **Compare like work.** Stratify by project, task class, difficulty, model and relevant environment. Identify the intended harness difference. Flag changed task mix, concurrent changes and missing activation. Show sample sizes, first-pass success, reopen and defect rates, elapsed time to verification, review and rework minutes, interventions, attempts, tokens and cost per verified task including failed attempts. Unknown cost stays unknown. Separate queue time from execution. Report counts and denominators beside rates.
   **Check** — A shift to easy tasks cannot yield a blanket improvement claim. A model upgrade concurrent with a skill change must show confounding. An increase in throughput with worse quality must show a trade-off.

5. **Connect observations to experiments.** Let the operator select a redacted Retro case, freeze its verifier and preview a Spec 41 comparison. Declare the primary metric, minimum useful effect, quality and cost limits, sample plan and uncertainty method before running. Keep mandatory controls in both arms. Exclude invalid pairs with reasons. If the interval crosses the decision boundary or the sample plan is incomplete, report insufficient evidence. Block adoption recommendations when quality guardrails fail. Keep observed workflow results separate from controlled results.
   **Check** — A faster arm with failing verification cannot win. A valid speed win without measured human attention makes no time-saving claim about the operator. Preview starts no jobs.

6. **Present results and close the loop.** Use one versioned report for CLI JSON, Studio Method and a read-only MCP tool. Show the cohort, coverage, effect size, uncertainty, limitations and evidence links. Offer keep, revise, retire or collect more evidence. Route changes through existing reviewed proposals. Record the prior digest, rollback path and follow-up window. Never auto-edit a harness or rank people.
   **Check** — Replay the same fixture through all three surfaces. Verify identical totals and caveats, redacted exports, no mutations and a visible follow-up regression after a simulated adoption.

## Acceptance criteria

A fresh checkout can replay a synthetic baseline and candidate offline. The operator can trace a result to its tasks, tell measured time from unknown time, see why a recommendation was withheld and preview the next experiment. Test missing fields, duplicate events, clock anomalies, concurrent tasks, abandoned work, selection bias and privacy deletion. Measure capture overhead and report it alongside pilot findings. Ship observation first and leave recommendations disabled until the comparison checks pass.
