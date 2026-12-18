# 09 · Inspect fleet freshness

Status — Implemented

The owner approved this Studio view on 2026-12-12 in the parallel fleet
implementation request. ADR-0010
assigns checks and publication to the producer.

## Input and limits

Read the optional local file `~/.keel/fleet-freshness.json` on demand.
Accept a JSON object with integer `version` 1 and a `snapshots` array.
Limit each read to 1 MiB plus one overflow byte and accept at most 500
observations. Target one local read under 100 ms and 16 MiB of additional
memory on a warm filesystem. Keep no history in the engine.

Each observation contains opaque strings `worker`, `repository`, `branch`
and `operation`. Exclude paths, URLs, prompts and credentials.
Require `local_head` and `remote_head` as full hexadecimal Git object IDs
or null, boolean `dirty`, ISO UTC `observed_utc` and nonnegative integer
`elapsed_ms` and `blocking_ms`. The producer reports `state` as `synced`,
`stale`, `unpublished`, `failed`, `diverged` or `unknown`.

## Acceptance

Show the observation time, worker, repository, branch, both revisions,
dirty flag, state, operation and both timings. Distinguish unavailable,
invalid and empty evidence. Show sample size and nearest-rank median
and 95th percentile blocking delay. Count observations, including repeated
checks. Never infer live status or run Git. Verify limits and invalid
inputs with fixtures and exercise filtering and timing in Studio tests.
Revisit the contract with the owner before adding live collection.

## Operator workflow

Open **Workers → Fleet freshness**. Studio reads the export when this
view opens or refreshes. The newest observation appears first. Select a
state to restrict the table and the blocking delay statistics. A dirty
flag indicates local edits independently of the reported sync state.
Inspect the checkout before acting on a past observation.

Use identifiers of up to 256 ASCII letters, digits, dots, underscores,
hyphens and slashes. Absolute paths and parent traversal are invalid.
Use UTC timestamps with seconds and a Z or +00:00 suffix. Timings must
fit JavaScript safe integers. Blocking time cannot exceed elapsed time.
An invalid row invalidates the export. Keel ignores additional fields.
