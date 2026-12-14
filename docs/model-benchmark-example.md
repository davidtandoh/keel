# A model can improve overall and still miss an important defect

**Illustration only.** These are invented observations for
[spec 14](specs/14-model-benchmarks.md). No model was run.

Compare two pinned revisions using the same harness, effort policy,
controls, fixtures and rubric. Use three paired repetitions per case.
Four cases × three pairs × two models gives 24 attempts. At a ceiling
of $0.25 each, the full plan is capped at $6.00.

## Try the offline commands

From the Keel source directory, use a local build and the bundled
[suite](../examples/benchmarks/suite.json) and
[results](../examples/benchmarks/results.json).

```sh
cargo build --locked
./target/debug/keel benchmark plan --suite examples/benchmarks/suite.json --json
./target/debug/keel benchmark score --suite examples/benchmarks/suite.json \
  --results examples/benchmarks/results.json
```

With an installed build, use `keel` in place of `./target/debug/keel`.
Add `--json` to the score command for per-case costs, timing sample counts,
critical failures, timeouts and unknowns. Both commands read local files
and write only to standard output on success. Neither command launches
a worker, reads a provider key or chooses a model for future tasks.

## Compare one decision across both plans

The [decision fixture](../examples/decision/fixture.json) asks whether to
restore a retired selector after finding it in an older checkout. A passing
answer cites the newer decision, rejects the restore and names a regression
test that keeps the retired entry point absent.

```sh
./target/debug/keel experiment plan --case examples/decision/method.json --json
./target/debug/keel benchmark plan --suite examples/decision/suite.json --json
```

| Question | What stays fixed | What changes |
| --- | --- | --- |
| Does the lookup skill help? | Baseline model, task and read-only control | Toggle `decision-lookup` |
| Does the model help? | Task, read-only control, skill off, harness and effort policy | Switch model revisions |

The [CLI test](../tests/benchmark.rs) checks the file fingerprints against
the fixture. For this example, hash compact UTF-8 JSON with sorted keys
and no trailing newline using SHA-256. The model case hashes `task`. The
method case hashes an object with `model` set to the suite baseline and
`task` set to that same task. Hash the JSON strings `task.control` and
`skill` separately for the two components.

Each plan has three pairs and a $1.50 ceiling. The 12 planned attempts
have separate plan identities. Keep their observations separate, even for
the shared baseline. Neither plan authorises execution.

### Replay the incomplete decision example

The [synthetic results](../examples/decision/results.json) cover only the
model plan. Five of the six planned attempts have invented results.
No model ran.

```sh
./target/debug/keel benchmark score --suite examples/decision/suite.json \
  --results examples/decision/results.json --json
```

| Pair | Baseline | Challenger | Comparison |
| --- | --- | --- | --- |
| 1 | Accepted, $0.12 | Accepted, $0.09 | Both passed |
| 2 | Rejected, $0.07 | Accepted, $0.08 | Challenger won |
| 3 | Accepted, $0.11 | Missing | Inconclusive |

Each model passed 2 of 3 planned attempts. The missing result earns no
pass and leaves the challenger’s total cost and cost per acceptance unknown.
The two reported charges add up to $0.17. The baseline spent $0.30 including
the rejection, or $0.15 per acceptance. Withhold a model ranking.

The frozen task defines `first_useful_event` as the first correct citation
of decision 2 at revision C. Measure `first_useful_ms` from attempt start
to that citation. Omit the time if the citation was never observed.
The full answer must still pass all three checks.

Only pair 1 had two accepted results. It supplies the single sample for
each median. The baseline cited the decision at 2,000 ms and finished at
8,000 ms. The challenger cited it at 1,500 ms and finished at 7,000 ms.

## Read the scorecard

This scorecard uses the original four cases. Their results cannot grade
the decision fixture because the plan fingerprints differ.

![Illustrative Studio scorecard. The challenger costs less and replies sooner, but misses two reviews.](model-benchmark-scorecard.svg)

This static preview follows the [Studio design guide](design.md).
The working scorecard is available as terminal text and JSON. The
numbers below are a text equivalent.

| Task | Baseline accepted | Challenger accepted | What to inspect |
| --- | ---: | ---: | --- |
| Repair a queued message | 2/3 | 3/3 | The message disappears only after its own receipt arrives. |
| Recover a past decision | 1/3 | 3/3 | Cite the superseding decision and leave the retired feature off. |
| Review a change | 3/3 | 1/3 | Identify both seeded defects and keep an unrelated change separate. |
| Adapt a screen for a phone | 2/3 | 2/3 | Preserve keyboard access, label visibility and the existing visual hierarchy. |
| **All planned attempts** | **8/12** | **9/12** | **Investigate the two lost reviews.** |

The challenger passes one more attempt overall. It also misses two reviews
the baseline passed. Inspect those failures before changing a default.
Three repetitions on four fixtures cannot establish a general preference.

## Reproduce the arithmetic

Each cell lists the baseline result first. A plus sign means accepted.
A minus sign means rejected. The execution order can differ from this
display order.

| Fixture | Pair 1 | Pair 2 | Pair 3 |
| --- | --- | --- | --- |
| Queue | `++` | `-+` | `++` |
| Decision | `-+` | `++` | `-+` |
| Review | `+-` | `++` | `+-` |
| Phone | `++` | `--` | `++` |

The challenger wins three pairs. The baseline wins two. Both pass six
and both fail one. If the baseline spent $1.60 and the challenger spent
$1.35 across all attempts, each accepted result cost $0.20 and $0.15
respectively, including failed work.

For the six pairs where both passed, suppose the times to a useful
reply in pair order were 1.8, 2.2, 3.0, 3.2, 4.0 and 4.2 seconds for
the baseline and 1.5, 1.8, 2.1, 2.3, 2.5 and 2.6 for the challenger.
The medians are 3.1 and 2.2 seconds. This comparison excludes the
challenger's two missed reviews. Read speed alongside reliability.

Remove the challenger's second review record. It now has 8 accepted
attempts out of 12 planned. The missing record makes that pair
inconclusive and the challenger cost per acceptance unknown. A report
that shows 8/11 or treats the missing attempt as free is wrong.

## Does a skill change the result?

A separate illustrative follow-up crosses both models with one optional
review skill. Keep the same mandatory controls in all four conditions.

| Model | Skill off | Skill on | Change in accepted reviews |
| --- | ---: | ---: | ---: |
| Baseline | 2/3 | 3/3 | +1 |
| Challenger | 1/3 | 3/3 | +2 |

This pattern would justify another trial on unseen reviews. It cannot
establish that either model always needs the skill. Run this as a
separate [component study](specs/07-isolated-method-experiments.md).

## Prepare a local comparison

Keep the two input files separate. The planner reads the suite again at
scoring time. Keep the original suite alongside the result file.

1. Copy the suite. Use version 1 and mark invented grades with
   `synthetic: true`. Set it to false only for operator-supplied evidence.
   This label records a declaration. Keel cannot verify a live model.
2. Pin the provider, exact model revision and harness build. Use
   `effort_policy_sha256` for a digest of the complete reasoning budget
   policy. Name-only effort labels across providers are insufficient.
   Use different policy digests when the policies differ. A different
   harness build or effort policy selects a configuration comparison.
3. Set 1–16 cases with distinct IDs and distinct SHA-256 digests. Each
   digest covers the immutable task material listed in
   [spec 14](specs/14-model-benchmarks.md#offline-contract). Keep private
   material outside the manifest. The example pins are placeholders.
   Use short portable identifiers of 1–64 ASCII letters, digits, dots,
   underscores or hyphens, starting with a letter or digit. Use lowercase
   hexadecimal digests. Keep secrets and identity details out of labels.
4. Choose a 32-bit unsigned seed, 3–16 pairs per case and a positive
   integer cost limit per attempt. One dollar equals 1,000,000
   microdollars. Preview the plan. Its one-based pair numbers and
   `first` field define the order. The other side follows immediately.
   The seed chooses who starts each two-pair block. The next pair
   reverses that order.
5. Supply version 1 results with the exact `plan_sha256` and an
   `attempts` array. Match each observation to a `case`, `pair` and
   `side` (`baseline` or `challenger`). Array order is immaterial.
   Use at most one observation per slot. Leave unavailable attempts out.
6. Record the observed case fingerprint and the observed configuration
   fingerprint in `observed_case_sha256` and `observed_config_sha256`.
   The configuration digest uses the four observed configuration fields
   encoded as compact UTF-8 JSON with keys sorted lexically. Compare it
   to the corresponding `baseline_sha256` or `challenger_sha256` in the
   plan. Never fill an unknown observation from the plan. Omit or use
   null for unknown fingerprints. Keel counts these as unverified.
7. Record `outcome` as `accepted`, `rejected`, `critical_failure`,
   `timeout` or `infrastructure_error`. Supply `elapsed_ms` as a
   nonnegative 32-bit integer. Optional `first_useful_ms` cannot exceed
   it. Optional `cost_microdollars` includes failed work. Omit an unknown
   cost or use null. Zero means known free work.
8. Recompute the scorecard. Critical failures count as failed grades
   when the pins match. Over-budget and unverified flags can overlap
   other statuses. Investigate every critical failure. Compare the
   `regressions` list with the missing and inconclusive counts before
   attributing a difference to the model.

Changing a pin, order, budget or suite changes the plan digest. Duplicate
or unplanned attempts invalidate the import. A changed observed identity
keeps the attempt in the reliability denominator and excludes that pair
from head-to-head wins. Only pairs where both succeeded with a recorded
time contribute to that timing comparison.
