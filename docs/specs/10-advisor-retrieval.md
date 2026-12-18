# 10 · Evaluate knowledge base retrieval for the advisor

Status — Implemented

The owner requested experiments on 2026-12-13. This specification covers
offline retrieval only. ADR-0011
defines the boundary. [Spec 02](02-orchestration-and-stage-pipeline.md)
keeps Firstmate optional.

## Question

Does ranking by term rarity help the advisor find the right note when
several notes share words? How often does either lookup return irrelevant
advice when the knowledge base has no answer?

## Contract

Run a developer script from the infra root with fixed synthetic notes,
direct questions, paraphrases and unanswerable questions. Label each
answerable question with one relevant note. Include both shared vocabulary
and unrelated negatives. Keep all fixtures in source. Accept no data paths.

Compare disabled lookup, a scan ranked by distinct matching terms and
SQLite FTS5 ranked by BM25. Use the same normalized words, any-term match,
stable ties by note ID and a three-note limit. Report ranked IDs per query.
Report embedding availability separately. Never simulate a model.

Measure recall at three and mean reciprocal rank at three over answerable
queries, counting misses as zero. Break out paraphrases. Count any result
on a negative as a false positive and report the rate over negatives.
Separate preparation time and index size from warm query p50 and p95.
Record versions, sample counts and limitations. For this small fixture
target under 1 MiB of SQLite pages and under 1 ms p95 per method.
Treat these as observations only.

## Verification

Run deterministic tests for ranking, abstention, metric denominators and
missing FTS5. Repeat the evaluation and compare rankings and scores.
Revisit scope only with owner approval for new data or runtime use.

## Optional local word vectors

Where macOS already has English word vectors, compare cosine similarity
of mean word vectors and reciprocal rank fusion with BM25. Use only
the existing fixture, unchanged tokenization and the three-result cap.
For fusion, sum 1 / (60 + rank) across each top three. Include a lexical
control requiring two shared terms. For semantics report both positive
cosines and a fixed 0.5 cutoff, chosen before scoring. Apply the cutoff
to the semantic input of fusion. Do not tune thresholds on these labels.

Report vocabulary coverage, vector revision, retrieval quality and
false positives separately. No downloads, model service or private data.
Time local vector loading separately from warm scoring. Bound the
in-memory vocabulary to 512 terms and vector dimension to 1024.
