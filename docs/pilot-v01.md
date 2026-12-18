# Workflow Pack Pilot v0.1 (`keel-pack` + Codex, `N=1`)

> **Caveat:** `N=1` single-pair pilot evaluating `keel-pack` + Codex, not Keel's admission governor. Replication is required (`N >= 5` across `>= 2` task families) before drawing general conclusions.

## Setup

One pair of Codex runs tackled the same task in isolated Git worktrees at the same commit: keeping a large cache from exhausting the housekeeping scan budget before other categories could be checked.

- **Arm A (Baseline):** Codex without `keel-pack` guidance (ran first).
- **Arm B (Method-Guided):** Codex with `keel-pack` guidance enabled.
- Both patches passed the predeclared acceptance checks.

## Recorded Metrics

| Metric | Arm A — Baseline | Arm B — Method-Guided | B vs A |
| --- | ---: | ---: | ---: |
| Outcome | accepted | accepted | 0 regressions |
| Wall time | 625.8s | 435.8s | -30.4% |
| Shell commands | 107 | 70 | -34.6% |
| Input tokens (including cached) | 6.84M | 3.48M | -49.1% |
| Output tokens | 17.0k | 13.4k | -21.4% |
| Blind review | 15/20 | 18/20 | +3 points |

## Interpretation & Limits

- The scorecard found no predeclared regression in this pair.
- Two other planned pairs had no results.
- Subscription pricing left dollar costs unknown.
- A single `N=1` task cannot establish a general advantage across tasks, models, or harnesses.

![Keel Studio Method view with experiment results and change proposals](assets/method-light.png)

## Plan Your Own Comparisons

- **Paired component comparisons** (such as toggling `keel-pack`): see the [method impact guide](method-impact.md) and `keel experiment plan --case docs/experiment-case.json`.
- **Model comparison benchmarks**: see the [benchmark scoring example](model-benchmark-example.md) for `keel benchmark plan` and `keel benchmark score`.
