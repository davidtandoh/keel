# 11 · Compare hosted embeddings on synthetic advisor cases

Status — Implemented

The owner approved this bounded hosted experiment on 2026-12-13.
ADR-0012 isolates it
from runtime behavior and the offline [spec 10](10-advisor-retrieval.md).

## Inputs and boundaries

Use text-embedding-3-small and text-embedding-3-large at default dimensions.
Send just the original 12 synthetic notes and 32 questions. Pin their
ordered text by digest. Reject fixture drift before network use.
Exclude labels, real prompts, voice data, configuration and private notes.
Never print secrets, service error bodies or vectors. No service writes
or provider configuration changes. Do not auto-run in tests or CI.

## Protocol

1. Request one batch of all 44 texts per model. Check response indices,
   dimensions, finite values and token usage. Bound replies to 4 MiB and
   set a 20-second socket timeout. Reject partial batches.
2. Compare normalized cosine top three, cosine with the existing 0.5
   cutoff, and BM25 fused with the thresholded results as in spec 10.
   Include raw ranks without abstention as an upper reference. Reuse
   the same tie-breaks and scoring. Record false positives on all eight
   negatives. The cutoff is a comparison point, not calibrated confidence.
3. For each available model, time one separate request per question on
   a reused connection, alternating which model goes first. Stop that
   model on error, no retries. At most 66 requests total. Report usage,
   batch delay, ranking time and nearest-rank query p50 and p95 separately.
   Compare the latter with the 150 ms whole-hook target. The timing sample
   is exploratory. Do not claim end-to-end gains from retrieval accuracy.
4. Exercise transport failures, opt-in, fixture binding, response validation,
   ranking and timing offline. Keep only the sanitized measurements.
