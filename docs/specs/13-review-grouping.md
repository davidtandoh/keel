# 13 · Measure review grouping on synthetic findings

Status — Implemented

The owner requested a test with the existing API credential on 13 December
2026. ADR-0014 limits this
approval to the standalone study of duplicate review findings described below.
The live experiment runner in spec 07 remains out of scope.

## Question and protocol

Can optional suggestions find additional duplicate reports without combining
distinct defects? Two findings match only when the trigger, observable
failure and required repair agree at the same boundary. A repeated report
after a partial fix can match. A different missing branch stays distinct.

1. Freeze 30 synthetic pairs with labels and reasons before inference.
   Reserve ten development pairs and twenty held-out pairs. Keep related
   cases together. Include exact matches, paraphrases, repeat reports and
   similar wording for different faults. Freeze the rendered requests too.
2. Show both originals in all arms. Compare no suggestions, identical text
   after trimming outer whitespace, and that local rule plus a predicate
   for each unresolved pair. Keep case, punctuation and internal spaces.
3. Use a fixed decision rule on both splits. At or above 0.95 suggest a
   group. At or below 0.05 suggest separate treatment. Otherwise abstain.
   Never tune on the held-out set. Count errors separately. Keep both
   originals separate on abstention or error. Do not change any gate.
4. Ask independent agents to judge disjoint subsets without labels or
   model output. Record disagreement. This provides a comparison for an
   agent already reading the findings. Human minutes, overrides and total
   cost savings require a later blinded, rotated workflow study.

## Boundaries and evidence

- Default to offline use. A deliberate hosted run accepts a key through a
  pipe only. Verify the fixed cases and rendered payloads before using it.
  Send only the shared rubric and synthetic finding text to the documented
  [Decisions endpoint](https://developers.openai.com/api/docs/guides/decisions)
  over HTTPS with gpt-6-luna. Exclude labels, paths to host files, task
  data, session messages and configuration. No redirects or retries.
- Cap the run at 30 requests, 2 KiB per request body, 8 KiB per response,
  an eight-second socket timeout and a two-minute batch deadline. Stop
  on error. The estimated budget is under USD 0.01 at the published
  USD 0.10 per million uncached input tokens. This is an estimate only.
- Store the model, request digest, per-case outcomes, probabilities,
  times and token counts. Exclude credentials and raw responses. Report
  per-split true groups, false groups per distinct pair, misses, abstentions
  and errors. Report median and nearest-rank p95 call latency. Verify
  metrics by offline replay. Test malformed replies and fixture drift
  without a key. A partial run cannot count as a complete comparison.
- Stop if anything suppresses a finding, changes a gate or leaks evidence.
  Any false group blocks expansion at this threshold. No result in this
  pilot authorizes deployment or establishes a human time saving.
