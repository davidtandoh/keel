# 32 · Generic trace backends, Day-0 local stories, and trajectory loop detection

Status — Approved

Decision record — ADR-0033

## Problem

Keel's tracing reader (`keel/src/traces.rs`) previously required an external MLflow server, leaving Day-0 setups without local Trace Stories, offering no guided add-on setup for alternatives such as Langfuse or Arize Phoenix, and lacking alternating-loop detection or aggregate trace analytics.

## Requirements

### 1. Open-Set Generic Trace Backends & Startup Bootstrap (`keel/src/trace_backends.rs`, `schema.rs`, `setup_hub.rs`, `tracing.rs`)

- Model tracing storage via three tiers and an open-set `TraceBackendRecipe` registry:
  - `local` (Day-0 default): zero external services; reads local harness transcripts and `~/.keel/traces/*.jsonl`.
  - `keel-hub`: pure-Rust `tailnet-only` OTLP HTTP hub across configured boxes.
  - External pluggable add-on backends (`langfuse`, `phoenix`, `mlflow`, `otlp`) with prerequisite probes (`docker`, `uv`/`python3`), port/protocol descriptors, and install/config snippets.
- Extend `TracingEngine` in `schema.rs` and regenerate `keel/docs/schema/fleet.schema.json` cleanly (retaining backwards compatibility for existing `mlflow` and `otlp` configs).
- Add `keel tracing backends [--json]` and `keel tracing bootstrap --backend <id> [--host <id>] [--config <path>] [--dry-run|--apply] [--json]` so startup setup can preview and write canonical tracing configuration cleanly.
- Expose `available_backends` in Setup Hub state (`GET /api/setup/state`) and accept all backends in `render_tracing_setup`.

### 2. Canonical Trace Stories, Loop Fingerprinting & Aggregate Analytics (`keel/src/traces.rs`)

- Return canonical Trace Summaries & Stories across `local` (session transcripts + `~/.keel/traces/*.jsonl`) and configured remote backends (`mlflow`, `langfuse`, `phoenix`, `otlp`).
- Detect both consecutive retries (`>= 5`) and **alternating stagnation cycles** (`A -> B -> A -> B`, e.g. repeated edit/test cycles) via a structured `loop_fingerprint` field (`detected`, `kind`, `cycle_tools`, `repeated_count`, `detail`).
- Attach aggregate `analytics` to `list_traces` / `GET /api/traces`: `total_traces`, `loop_count`, `loop_rate`, `error_count`, `error_rate`, `p50_duration_ms`, `p95_duration_ms`, `top_failing_tools`, `by_harness`, `by_model`, and `source_backend`.

## Verification

- `cargo test --locked --test spec32_tracing_backends` passes (local Day-0 synthesis, alternating cycle detection, analytics p50/p95 math, generic backend recipes & dry-run bootstrap, zero PII/secrets).
- `cargo test --locked checked_in_schema_matches_generator` and `cargo test --locked public_tree` pass.

## Reopened for the January v1 cut

The owner approved reopening this specification on 2026-12-20 for the January v1 cut: verify hub-and-spoke tracing by reading a unique host-tagged canary back from the hub and reporting configured, sent and observed states. Set the status back to Implemented when this work merges.

### MLflow verification contract

- Preview reports `configured` without writing an attempt. Apply sends a
  unique 128-bit OpenTelemetry trace ID with the spoke's `host.name`.
- A successful collector response advances the state to `sent`. The
  CLI and Studio authenticate each MLflow request to
  `GET /api/2.0/mlflow/traces/{request_id}/info`.
  Request the exact ID with MLflow's `tr-` prefix. On HTTP 404, try the
  bare ID once. Verify the returned experiment against the designated
  experiment, match the ID with or without the prefix and require a timestamp
  at least as recent as the start of the send in milliseconds.
  Require `trace_info.status` to equal `OK`. An `ERROR`, `IN_PROGRESS`,
  unknown or missing status leaves delivery unconfirmed (`not_found_yet`).
- The CLI and Studio report `observed` only when the current read proves
  delivery. On failure, show `delivery unconfirmed`. Collector counters,
  matching tags and older traces cannot establish delivery. Trace list
  pagination and project filters do not affect verification. Report
  `canary.reason` for unconfirmed attempts as `send_failed`,
  `not_configured`, `hub_unavailable`, `auth_required` or `not_found_yet`.
- Verify the wire payload and reader contract with the offline
  `mlflow_canary` test and the Studio states with `RetroTracing.test.tsx`.
  See the [CLI procedure](../cli-reference.md#verify-an-mlflow-spoke).

### PR #252 follow-up

The MLflow 2.0 `/info` route is deprecated. Live MLflow 3.x interop
remains unverified. Verify the route and response against a live 3.x
hub before claiming compatibility.
