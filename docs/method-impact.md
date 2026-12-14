# Does a component earn its cost?

Open **Method → Method impact** in Studio or inspect `impact` in
`keel method --json`. The badge shows the 95th percentile of time to the
first assistant message when available. A skill's inspector shows only
comparisons for that skill. Each result applies to the recorded version.

```text
Local timing report ─┐
                      ├─ Method API → Studio → human review
Matched trial log ───┘
```

Timings help locate a delay. Only matched trials compare results with
a component enabled and disabled. Keel reads both files at Method refresh.
It never runs an experiment, edits a profile or disables a guard.

The [isolated runner](specs/07-isolated-method-experiments.md) is proposed.

## Session timing

Place an aggregate report in `~/.keel/session-latency.json` on the Studio
server. The optional `measured_utc` is an RFC 3339 timestamp. Under
`metrics_ms`, each observed metric has a sample count `n` (1–4096) and integer
`p50` and `p95` in milliseconds. Missing metrics remain unobserved.

| Metric | What it measures |
|---|---|
| `first_message` | Turn start to first assistant item, including commentary |
| `first_token` | Runtime time to first model token for completed turns |
| `outside_command` | Single-command call duration minus command execution |
| `hook_overlap` | Concurrent hook time in calls with matched hook batches |
| `compaction` | Time spent compressing context |

The snapshot can age. Check its timestamp and sample counts. Hook overlap
can include other work. Avoid attributing it to an individual hook.

## Preview a paired experiment

From the Keel checkout, preview the [synthetic case](experiment-case.json).

```sh
keel experiment plan --case docs/experiment-case.json --json
```

The sample compares the same policy and formatter with and without a design
skill. Three pairs would require six attempts. At 125,000 microdollars per
attempt the ceiling is $0.75. The command reads one regular JSON file up to
64 KiB and prints a preview. It starts no workers and grants no spending
authority. Studio continues to read operator-supplied results.

Replace the sample pins with lowercase SHA-256 digests. Hash the frozen
task bundle, including the fixture, prompt, model revision, effort, tools,
harness, resource class, checks and rubric. Set `frozen_case_sha256` to that
digest. Use distinct identifiers and content digests for each declared
component. Put every safeguard in `required`. Select one `optional` identifier
with `vary`. The planner cannot verify the contents behind these declarations.

Choose 3 to 64 pairs and a 32-bit unsigned seed. Keep the seed for repeatable
order. Each pair contains both arms. The plan digest covers the compact,
sorted-key JSON output without `plan_sha256`. Changing any pin, budget or
seed changes the digest. A review of this preview cannot establish runtime
activation, isolation or benefit.

## Capture one comparison

Choose a representative task and fix its acceptance checks before testing.
Use identical starting files, harness, model revision, reasoning effort,
permissions and required safeguards. Change one optional component. Vary
run order, use isolated sessions and score outputs blind. Confirm actual
activation from the runtime. Leave out unverified pairs.

Store an array in `~/.keel/method-trials.json`. This synthetic example shows
one pair. Repeat with unique IDs and real measurements.

```json
[
  {
    "kind": "skill", "component": "example", "version": "v1",
    "model": "model-revision", "harness": "local", "effort": "high",
    "task": "fixture-build", "date": "2026-01-02",
    "pairs": [
      {
        "id": "run-1",
        "off": {"active": false, "passed": true, "ms": 1200, "tokens": 800},
        "on":  {"active": true,  "passed": true, "ms": 1600, "tokens": 950}
      }
    ]
  }
]
```

Each pair records whether the entire task passed, elapsed milliseconds and
total tokens. Use public-safe labels of up to 80 ASCII letters, digits, dots,
underscores or hyphens starting with a letter or digit. Supported kinds
are `skill`, `hook`, `rule`, `tool` and `workflow`. Keep each regular file
within 128 KiB. Keel considers up to 64 comparisons of 1–64 pairs each.
Missing activation, reversed arms or repeated pair IDs invalidate a comparison.
The person recording the trial attests that the two arms are comparable.

Keel reports mean enabled minus disabled time and tokens per pair. Positive
values mean extra cost. Fewer than three pairs need more evidence. At three
or more pairs, compare pass counts first. If both arms always fail, fix
the task or checks first. For equal nonzero pass counts, “No measured gain”
means neither cost fell. “Mixed costs” means one fell while the other rose.
“Lower cost” means at least one fell and neither rose.

These are descriptive observations. Check individual failures, noise and rare
workflows before changing a default. Repeat after a model or component update.
