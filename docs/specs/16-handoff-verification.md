# 16 · Explain a recorded handoff

Status — Implemented

The owner accepted this change on 2026-12-14. ADR-0017
extends the Fleet freshness view. A clean checkout can be on the wrong
revision. A checkout at the remote tip can have edits. Show the check
that the producer made before anyone relies on the checkout.

## What the operator needs

In Workers → Fleet freshness, keep sync state, dirty flag, revisions,
operation and timing visible. In the same row, answer three questions.

1. What revision did the operation expect?
2. Did the producer verify this operation at the recorded time?
3. Why did it accept or refuse the handoff?

Keep the recorded verdict separate from the current state of the machine.
A verified read cannot authorise a future write or imply that a worker
used the decision. Retain the existing blocking delay sample, median
and 95th percentile across observations. Include refused checks.

## Compatibility and privacy

Read the existing version 1 local export. No additional request, Git
command, provider call, prompt hook or stored history. Preserve the
1 MiB file bound and 500-row limit. Budget at most 100 ms per warm
read and 16 MiB of extra memory on the reference host.

- A legacy observation has no verification fields. Render **Not recorded**.
  Never infer a pass from identical commits. Preserve the legacy API shape.
- A recorded observation supplies a boolean `verified` and a producer
  `reason` code. A missing partner, null verdict or mistyped value
  invalidates the export. An optional `expected` may be null or a full
  40 or 64 hexadecimal digit revision. A revision alone conveys no verdict.
- Keep the producer's verdict. Map known codes to fixed labels in the
  reader. Preserve unknown outcomes as **Other reason** without returning
  or displaying the raw reason. Ignore unrelated extra fields. Keep
  coverage, phase, paths, prompt content, branch URLs, credentials,
  baseline tokens and free-form errors outside the projection.
- Show **Verified** or **Not verified** in text alongside the reason.
  Make full revisions available with keyboard and touch. Distinguish
  unknown from missing evidence. Retain the existing state filter. Do
  not add a new source of checkout truth, approval button or live link.

## Acceptance

| Producer observation | Required result |
| --- | --- |
| Same heads, dirty, `verified=false`, `local_edits` | Synced, dirty, not verified, local edits |
| Stale, `verified=true`, `pinned_revision` | Stale, verified for the pinned read |
| Unknown ancestry, `verified=false`, `unexpected_revision` | Unknown sync, not verified, expected revision differs |
| Check timed out, `verified=false`, `unavailable` | Not verified, check unavailable. Keep elapsed and blocking time |
| Clean exact resume, `verified=true`, `verified` | Verified for this observation |
| No verification fields | Not recorded, no approval claim |
| Unrecognised reason with a valid boolean | Keep verdict, display Other reason and discard raw text |
| Secret-shaped extra data or an invalid verdict | No raw content in the API, UI or errors. Reject invalid verdicts |

Exercise the real reader and Studio at desktop and phone widths. Include
two rows with matching heads and opposite verification results. Reopen
after a failed refresh and ensure old success cannot replace the error.
Measure the full-bound export. A different producer schema, persistent
collection, evidence across sessions or outbound links require a new
decision.
