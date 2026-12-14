# Keel Implementation Specifications

Read the [Keel guide](../context.md) first. The status column describes
spec review. Check implementation evidence below before planning a change.
In the full checkout, infra decision records govern the
shared contracts. In a standalone checkout use the local guide and tests.

The first four specifications came from the 2026-12-05 architecture interview. Each specification is reviewable independently
and executed strictly in order after owner approval.

## Phase 1 review status

| # | Specification | Linked ADR | Focus | Status |
|---|---|---|---|---|
| 15 | [Host health and worker admission](15-host-health.md) |  | Hold new background work under pressure | Approved |
| 16 | [Explain a recorded handoff](16-handoff-verification.md) |  | Distinguish the producer verdict from Git sync | Approved |
| 18 | [Fleet sync after updates](18-fleet-sync.md) |  | Manual comparison of source, installed, running and client evidence | Approved |

For Spec 18, the [manual comparison](../fleet-compare.md) reads local evidence
through the [CLI](../../src/fleet_compare.rs). [Fixtures](../../tests/fleet_compare.rs)
cover identity, replay, disclosure and limits. Remote refresh, staging
and operational changes require separate approval.

## Ordered Roadmap

| # | Specification | Linked ADR | Focus | Status |
|---|---|---|---|---|
| 01 | [Studio UI v5 and Worker View](01-studio-ui-and-worker-glass.md) |  | Compiled embedded React/Vite Studio UI, pluggable `session_backend` (`herdr` default, `rex` / `tmux` peers), single-origin WebSocket proxy, audited Watch/Takeover | Draft — Ready for Review |
| 02 | [Composable Orchestration and Declarative AI-DLC](02-orchestration-and-stage-pipeline.md) |  | Shared Firstmate → `keel dispatch` spine, Verbatim Task Envelopes, 7 research-backed orchestration primitives, generic YAML `StagePipeline` with `no-mistakes` and `Lavish` gates | Draft — Ready for Review |
| 03 | [Two-Tier Entity Catalog and Fleet Telemetry](03-entity-catalog-and-telemetry.md) |  | Repo-local `catalog-info.yaml` (`keel catalog init`) + estate overrides, `5 Projects` grouping, cross-host skill telemetry (`unused` vs `dormant`), live GitHub Actions billing and `recent_runs` | Draft — Ready for Review |
| 04 | [Runtime Consolidation and Worktree Ergonomics](04-runtime-consolidation.md) |  | Native Rust quota probing (`quota-axi` fallback), `treehouse` retirement + modern worktree patterns (`Worktrunk`, `Clash`, `gwq`, `gtr`), pinned optional mobile glass, MLflow `3.18.0` rollout, and PAK skill disambiguation | Draft — Ready for Review |
| 05 | [Studio and delivery guarantees](05-studio-and-delivery.md) |  | Operator workflow and delivery | In progress |
| 06 | [Skill evidence and public release](06-skill-evidence-and-public-release.md) |  | Paired evaluation and release boundaries | Proposed |
| 07 | [Isolated method experiments](07-isolated-method-experiments.md) |  | Offline planning only | Approved |
| 08 | [Design records](08-design-records.md) |  | Preserve intent before coding | Owner direction |
| 09 | [Fleet freshness](09-fleet-freshness.md) |  | Checkout observations and hook latency | Approved |
| 10 | [Advisor retrieval evaluation](10-advisor-retrieval.md) |  | Compare offline lookup methods | Approved |
| 11 | [Hosted advisor comparison](11-hosted-advisor-benchmark.md) |  | Compare two hosted embedding models on synthetic notes | Approved |
| 12 | [Knowledge proposal status](12-kb-proposals.md) |  | Display verified PAK proposals | Approved |
| 13 | [Review grouping pilot](13-review-grouping.md) |  | Synthetic findings and offline replay | Approved |
| 14 | [Model benchmarks](14-model-benchmarks.md) |  | Plan model comparisons and score supplied results offline | Approved |
| 17 | [Read bounded memory diagnostics](17-memory-diagnostics.md) |  | Diagnostics, coverage and MCP redaction | Approved |
| 19 | [Benchmark-driven change proposals](19-benchmark-change-proposals.md) |  | Offline hash-keyed proposals, single-use grants and verified rollback | Approved |
| 20 | [Host housekeeping and graduated yellow admission](20-host-housekeeping-and-yellow-admission.md) |  | Pressure-aware health calibration, opt-in throttled yellow admission, and tiered housekeeping | Approved |
| 21 | [Sidecar and adapter drift, safety preflight, and owner delegation](21-sidecar-and-adapter-version-sync.md) |  | Cross-host sidecar/adapter drift, upstream/fork origin checks, safety preflight and owner delegation | Approved |
| 22 | [Simplify Keel vocabulary for first-time readers](22-vocabulary-simplification.md) |  | Plain-language replacements, CLI/config aliases, schema_version migration order | Approved |

## Shared Invariants

All specifications inherit the hard invariants in [`keel/AGENTS.md`](../../AGENTS.md):

1. Single static `keel` Rust binary with zero Node.js runtime dependency.
2. Zero private estate identifiers, hostnames, usernames, or secrets under `keel/`.
3. No blind sleeps; explicit bounded reads, queues, caches, and timeouts.
4. Read-only by default; dry-run preview before every mutation; structured JSON receipts on apply.
5. Deterministic offline conformance tests in `keel/tests/conformance.rs`.

## Implementation evidence

The roadmap above records design intent. Use the following boundaries when
deciding what a working installation can do. A simulated browser test
exercises the interface. It cannot establish live backend availability.

| Spec | Present in the source | Remaining acceptance work |
| --- | --- | --- |
| 01 | The [Studio tests](../../ui-src/tests/studio.spec.ts) exercise six workspaces, split watch, authenticated input transitions with simulated responses, project selection and keyboard access. The [backend](../../src/session_backend.rs) resolves session adapters. | Verify watch, handback, disconnect and recovery against each installed backend. Check the phone layout on a real device with multiple busy hosts. |
| 02 | [Dispatch](../../src/dispatch.rs) records admitted envelopes. [Pattern tests](../../tests/orchestration_pipeline.rs) exercise reducers and gates. [Loop execution](../../src/loop_runner.rs) shares the budget check and still runs explicit commands. | Trace one immutable envelope through the external coordinator, lease, launch, stage gates and terminal receipt. Exercise interruption at each durable boundary. |
| 03 | [Catalog and telemetry tests](../../tests/catalog_telemetry_ci.rs) cover inventory and aggregation primitives. The [Method view](../../ui-src/src/views/Method.tsx) separates observed zero, previous use and missing history. | The [shell service](../../src/ui.rs) still reads the local method inventory. Connect bounded remote snapshots, expose freshness per source and test missing hosts before claiming fleet-wide usage. |
| 04 | [Native quota](../../src/quota_native.rs) and [worktree](../../src/worktree.rs) code exist. Studio can open an optional Omnigent origin. | An operator link conveys no upgrade authority. Verify a pinned mobile client through the existing tool owner before introducing another version writer. Keep tool removal and live service rollouts separate. |
| 05 | [Studio](../../ui-src/src/views/Method.tsx) and delivery controls exist. | Verify interruption recovery against real workers. |
| 06 | [Method impact](../method-impact.md) reads manually recorded pairs. | Run a controlled pilot and verify the release checklist. |
| 07 | [Offline planning](../method-impact.md#preview-a-paired-experiment) checks pinned cases without dispatch. | The experiment runner, isolation adapter, blinded scoring and verified export remain proposed. |
| 08 | The [local preflight](08-design-records.md#local-preflight) checks a selected proposal. CI checks the index. | Review scope and ordering in every architecture change. |
| 09 | The [local reader](../../src/fleet_freshness.rs) serves [Workers → Fleet freshness](../../ui-src/src/views/Freshness.tsx) through `GET /api/fleet-freshness`. [Studio tests](../../ui-src/src/views/Freshness.test.tsx) cover filtering and timing. | Verify producer exports on operating hosts. Keel does not collect or sync checkouts. |
| 10 | The [offline retrieval study](10-advisor-retrieval.md) compares disabled, keyword, SQLite and local word-vector lookup on synthetic notes. | Hosted evaluation has separate scope in spec 11. No runtime integration approved. |
| 11 | The [hosted comparison](11-hosted-advisor-benchmark.md) and its offline replay cover two embedding models and hybrid search. | Validate on unseen examples before choosing a threshold. No live advisor integration approved. |
| 12 | The [snapshot reader](../../src/method/proposals.rs) validates local PAK reports. The [Studio inspector](../../ui-src/src/views/Proposals.tsx) shows approval and transfer separately. | Refresh with PAK after changes. Verify on each host before relying on shared storage. |
| 13 | The [synthetic grouping pilot](13-review-grouping.md) compares local and hosted results with blind agent judgments. | Verify reviewer effort separately before considering adoption. |
| 14 | [Offline planner](../../src/benchmark.rs) and [scorecard](../../src/benchmark/score.rs) replay the [worked example](../model-benchmark-example.md). [Tests](../../tests/benchmark.rs) cover missing evidence, identity changes and a [decision shared with spec 07](../model-benchmark-example.md#compare-one-decision-across-both-plans). | Live execution, trusted receipts, Studio integration and routing remain outside this scope. |
| 16 | The [reader](../../src/fleet_freshness.rs) validates recorded handoffs and maps producer reasons to display labels. [Studio tests](../../ui-src/src/views/Freshness.test.tsx) cover legacy observations, refused checks and refresh failures. The [browser test](../../ui-src/tests/studio.spec.ts) opens full revisions by keyboard and touch. | Verify exports from deployed producers on operating hosts. |
| 20 | [Governor calibration](../../src/governor.rs), [router admission](../../src/router.rs), [bounded housekeep](../../src/housekeep.rs), and [`keel_housekeep` MCP](../../src/mcp.rs) implement cold-swap vs active-pressure calibration, opt-in throttled `Yellow` admission, Tier 0/1/2 housekeeping, and `CR-002` redaction, verified in [housekeep tests](../../tests/housekeep.rs). | Monitor opt-in `yellow_max_background_workers` behavior and Tier 1 cache/worktree reclaim across operating hosts. |
| 21 | [Spec 21](21-sidecar-and-adapter-version-sync.md), [component.rs](../../src/component.rs), [schema.rs](../../src/schema.rs), and [spec21_component_sync.rs](../../tests/spec21_component_sync.rs) implement `components.lock` v2, `source_override`, `upstream`/`fork` origin drift checks, adapter alignment, and `--execute --plan-hash` safety preflight + owner delegation. | Verify live multi-host owner delegation across operating hosts using `--execute --plan-hash` after dry-run preview. |
| 22 | [Spec 22](22-vocabulary-simplification.md) Step 1 and Step 2 are implemented: [CLI](../../src/main.rs) exposes thin aliases (`cleanup`, `inbox`, `skill-review`) and Day-0 start-here `--help` grouping, verified in [CLI alias tests](../../tests/spec22_cli_aliases.rs). | Step 3 (`schema_version: "3"` dual-read config migration) remains deferred until external v2 manifest adoption warrants it. |
