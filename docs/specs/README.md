# Keel Implementation Specifications

Read the [Keel guide](../context.md) first. **Implemented** means the main
branch contains the code, study or process for the stated Keel scope.
The [evidence table](#implementation-evidence) identifies remaining checks.
Verify deployment, external integrations and live acceptance separately.

In the full checkout, infra decision records govern the
shared contracts. In a standalone checkout use the local guide and tests.

The first four specifications came from the 2026-12-05 architecture interview.
Use [spec 08](08-design-records.md) to check approval before new work.

## Phase 1 review status

| # | Specification | Linked ADR | Focus | Status |
|---|---|---|---|---|
| 15 | [Host health and worker admission](15-host-health.md) |  | Hold new background work under pressure | Implemented |
| 16 | [Explain a recorded handoff](16-handoff-verification.md) |  | Distinguish the producer verdict from Git sync | Implemented |
| 18 | [Fleet sync after updates](18-fleet-sync.md) |  | Manual comparison of source, installed, running and client evidence | Implemented |

For Spec 18, the [manual comparison](../fleet-compare.md) reads local evidence
through the [CLI](../../src/fleet_compare.rs). [Fixtures](../../tests/fleet_compare.rs)
cover identity, replay, disclosure and limits. Remote refresh, staging
and operational changes require separate approval.

## Ordered Roadmap

| # | Specification | Linked ADR | Focus | Status |
|---|---|---|---|---|
| 01 | [Studio UI v5 and Worker View](01-studio-ui-and-worker-glass.md) |  | Embedded Studio, session adapters, WebSocket proxy and control leases | Implemented |
| 02 | [Composable Orchestration and Declarative AI-DLC](02-orchestration-and-stage-pipeline.md) |  | `keel dispatch`, task envelopes, seven orchestration patterns and pipeline gates | Implemented |
| 03 | [Two-Tier Entity Catalog and Fleet Telemetry](03-entity-catalog-and-telemetry.md) |  | Catalog overrides, cross-host skill telemetry, billing and recent workflow runs | Implemented |
| 04 | [Runtime Consolidation and Worktree Ergonomics](04-runtime-consolidation.md) |  | Native quota probes, worktree operations and migration tools | Implemented |
| 05 | [Studio and delivery guarantees](05-studio-and-delivery.md) |  | Operator workflow and delivery | Implemented |
| 06 | [Skill evidence and public release](06-skill-evidence-and-public-release.md) |  | Paired evaluation and release boundaries | Proposed |
| 07 | [Isolated method experiments](07-isolated-method-experiments.md) |  | Offline planning only | Implemented |
| 08 | [Design records](08-design-records.md) |  | Preserve intent before coding | Implemented |
| 09 | [Fleet freshness](09-fleet-freshness.md) |  | Checkout observations and hook latency | Implemented |
| 10 | [Advisor retrieval evaluation](10-advisor-retrieval.md) |  | Compare offline lookup methods | Implemented |
| 11 | [Hosted advisor comparison](11-hosted-advisor-benchmark.md) |  | Compare two hosted embedding models on synthetic notes | Implemented |
| 12 | [Knowledge proposal status](12-kb-proposals.md) |  | Display verified PAK proposals | Implemented |
| 13 | [Review grouping pilot](13-review-grouping.md) |  | Synthetic findings and offline replay | Implemented |
| 14 | [Model benchmarks](14-model-benchmarks.md) |  | Plan model comparisons and score supplied results offline | Implemented |
| 17 | [Read bounded memory diagnostics](17-memory-diagnostics.md) |  | Diagnostics, coverage and MCP redaction | Implemented |
| 19 | [Benchmark-driven change proposals](19-benchmark-change-proposals.md) |  | Offline hash-keyed proposals, single-use grants and verified rollback | Implemented |
| 20 | [Host housekeeping and graduated yellow admission](20-host-housekeeping-and-yellow-admission.md) |  | Pressure-aware health calibration, opt-in throttled yellow admission, and tiered housekeeping | Implemented |
| 21 | [Sidecar and adapter drift, safety preflight, and owner delegation](21-sidecar-and-adapter-version-sync.md) |  | Cross-host sidecar/adapter drift, upstream/fork origin checks, safety preflight and owner delegation | Implemented |
| 22 | [Simplify Keel vocabulary for first-time readers](22-vocabulary-simplification.md) |  | Plain-language help and CLI aliases (steps 1 and 2) | Implemented |
| 23 | [Fleet discovery and zero-friction UI onboarding](23-fleet-onboarding-and-discovery.md) |  | Agentless Tailscale/SSH discovery, isolated known_hosts, strict loopback Studio onboarding | Implemented |
| 24 | [Fleet pressure recovery, unified housekeeping, and 1-click remediation](24-fleet-recovery-and-remediation.md) |  | Unified housekeep/inspect reclaim, remote housekeep, swap attribution, threshold tuning, 1-click Decisions actions, Antigravity quota fix | Implemented |
| 25 | [Context-aware worker glass handoff and unified Studio setup hub](25-workers-glass-and-setup-hub.md) |  | Independent Setup progress, Watch auto-expand, frictionless Takeover, live REx/Omnigent handoff, Spec 23 Phase 2 signed deploy, Unified Setup Hub | Approved |
| 26 | [Generic cross-host skill discovery and coverage-aware telemetry](26-generic-skill-discovery-and-telemetry.md) |  | Repo-local/plugin/Cursor/env skill discovery, PAK-optional chrome, cross-host HostTelemetry SSH merge, coverage-aware labels | Implemented |
| 27 | [Studio Quiet Craft, less text, and high-signal visuals](27-studio-quiet-craft-and-less-text.md) |  | InfoTip prose reduction, ActivityTimeline swimlanes, KPI sparklines, Quiet Craft stone/charcoal tokens | Implemented |
| 28 | [Single-host & multi-box Day-0 onboarding, SKILL.md, and public README overhaul](28-day0-multi-box-onboarding-skill-readme.md) |  | Hosted agent-install SKILL.md, multi-box + single-laptop README hook, 30s quickstart, extracted Pilot v0.1 doc | Implemented |
| 29 | [Lightweight macOS menu-bar companion](29-macos-menubar-companion.md) |  | Pure Swift 6 NSStatusBar companion polling loopback Studio + Start/Stop + build-dmg.sh | Implemented |
| 30 | [Shareable `keel report --share` & interactive Quiet Craft `/keel` landing page](30-shareable-report-and-interactive-surface.md) |  | Allowlisted Markdown/JSON/SVG telemetry card (`--share`) + interactive `/keel` landing page and hosted `SKILL.md` | In progress |
| 31 | [README screen-to-screen GIFs & 40-second Apple-vibe launch video](31-readme-gifs-and-launch-video.md) |  | Public-safe `<=2.5 MiB` README GIF walkthroughs (`overview-tour`, `workers-takeover`) + external 40s Remotion MP4 | In progress |
| 32 | [Generic trace backends, Day-0 local stories, and trajectory loop detection](32-generic-trace-backends-and-local-stories.md) |  | Open-set TraceBackendRecipe bootstrap (`local`/`keel-hub`/`langfuse`/`phoenix`/`mlflow`/`otlp`), Day-0 synthesis, alternating loop detection, analytics | Implemented |
| 33 | [Retro vocabulary, 1-click Pin to Eval, and skill-to-trace attribution](33-retro-vocabulary-pin-to-eval-and-skill-attribution.md) |  | `keel retro` (+ `backpass` alias), 5-harness datasets, `retro.pin_trace`, `GET /api/retro` attribution, Flows/Method/SetupHub Studio UX | Approved |
| 34 | [Coding-agent tracing, Skill Health, and Retro showcase + GIFs](34-readme-tracing-retro-showcase-and-gifs.md) |  | Tracing and Method walkthroughs, README and install skill | Implemented |
| 35 | [Fleet security layer, opt-in box watchdog, and generic OSS sensors](35-fleet-security-layer.md) |  | Tier 1 pure-Rust scan, Tier 2 opt-in local watchdog (`launchd`/`systemd`), Tier 3 OSS sensor recipes (`osquery`, `mcp-scan`, `falco`, `lulu`, `lynis`), Studio Security view | Implemented |
| 36 | [Composable Method Pack, Studio polish, and deterministic filming seed](36-composable-method-pack-and-studio-polish.md) |  | Method Pack L0 budget composer, Setup Hub & cross-view Studio polish, zero-PII `keel ui --demo` fixture seed | Implemented |
| 37 | [Tailscale peer health telemetry and verified SSH host-key seeding (Phase 1)](37-tailscale-native-fleet-extensions.md) |  | Passive peer health (`KeyExpiry`, `LastSeen`, relay kind), `sshHostKeys` TOFU relief with `Plan → Confirm` rotation/conflict guards, Day-0 4-view rail | Implemented |
| 38 | [Cross-machine harness profile sync and read-only MCP plan](38-harness-profile-sync-and-mcp-plan.md) |  | Allowlisted preferences, host-aware trust, additive assets and read-only fleet planning | Implemented |
| 39 | [Human action tiers and Tier A Studio actions](39-human-action-tiers-and-studio-actions.md) |  | Three-tier human action UX, `GET /api/doctor`, and guarded `fleet.init` / `catalog.init` / `tracing.auth_init` | Implemented |
| 40 | [Keel as an agent OS (fleet oversight)](40-agent-os-oversight.md) |  | Agent-OS framing, richer worker lifecycle states, and staged Read / Propose / Act MCP growth | Implemented |
| 41 | [Bounded paired ablation and benchmark runner](41-paired-ablation-and-benchmark-runner.md) |  | Isolated `off` vs `on` worktree/config runner, deterministic verifiers, attested `results.json`, and retirement proposals | Implemented |
| 42 | [Distinctive brand marks and visual identity across Keel Studio](42-distinctive-brand-marks-and-visual-identity.md) |  | Board-wide icon grammar: offline `<BrandMark />` logos for agents/tools + unified domain & action iconography | Implemented |
| 43 | [Overview page v1](43-overview-page-v1.md) |  | Truthful attention, stop and multi-machine summaries; dual-mode acceptance pending | Approved |
| 44 | [Workers page v1](44-workers-page-v1.md) |  | Attention triage, detail pane, amber input parity, host honesty, dual-mode acceptance | Approved |
| 45 | [Method page v1](45-method-page-v1.md) |  | Method page audit, explicit percentage contract (K12), multi-machine/demo honesty, and v1 acceptance criteria | Implemented |
| 46 | [Generic notifications v1](46-notifications-v1.md) |  | Observed-state notification events, OS desktop & webhook channels, anti-spam controls, and Studio toasts | Approved |
| 47 | [Context Hub v1 and Projects pilot](47-context-hub-v1-and-projects-pilot.md) |  | Committed `context-hub.yaml` contract, offline validator, read-only preview, single-use per-repo grants and scoped delivery receipts | Approved |
| 49 | [Harness effectiveness and workflow productivity](49-harness-effectiveness.md) |  | Verified outcomes, human attention, rework and controlled comparisons | Approved |
| 50 | [Historical workflow analysis and benchmark discovery](50-workflow-benchmark-discovery.md) |  | Retro evidence, proposed comparisons and advisor evaluation | Approved |
| 52 | [Patch-loop and churn hotspot detector](52-patch-loop-and-churn-hotspot-detector.md) |  | Deterministic thrash classification, 7-day churn hotspots, coverage honesty and an opt-in intervention ladder | Approved |
| 53 | [On-demand context and context efficiency](53-on-demand-context-and-context-efficiency.md) |  | Small stable core, bounded Context Hub lookup, cacheable prefixes and paired evaluation | Approved |
| 54 | [Launch Anywhere, tag routing and clone hints](54-launch-anywhere-tag-routing-and-clone-hints.md) |  | Health-aware automatic placement, declared host tags, repository identity and clone paths shown before confirm | Approved |
| 55 | [Personal Model Benchmarks v1](55-personal-model-benchmarks-v1.md) |  | Compare a new model with the current one on real tasks from local history; proof gate required before Studio work | Approved |
| 56 | [Deterministic retrieval for shared agent context layers](56-deterministic-context-retrieval.md) |  | Pinned snapshots, explicit selectors, supersession links, byte-identical slices, receipts and an optional additive ranking seam | Approved |
| 57 | [Remote `job.dispatch`, guarded clone and live placement](57-remote-job-dispatch-and-guarded-clone.md) |  | Remote worker dispatch contract, workspace-root containment, argv-safe guarded clone, and live Anywhere/tag routing | Approved |

## Shared Invariants

All specifications inherit the hard invariants in [`keel/AGENTS.md`](../../AGENTS.md):

1. Single static `keel` Rust binary with zero Node.js runtime dependency.
2. Zero private estate identifiers, hostnames, usernames, or secrets under `keel/`.
3. No blind sleeps; explicit bounded reads, queues, caches, and timeouts.
4. Read-only by default; dry-run preview before every mutation; structured JSON receipts on apply.
5. Deterministic offline conformance tests in `keel/tests/conformance.rs`.

## Implementation evidence

Use these boundaries when assessing a working installation. A simulated browser test
exercises the interface. It cannot establish live backend availability.

| Spec | Present in the source | Remaining acceptance work |
| --- | --- | --- |
| 01 | The [session adapters](../../src/session_backend.rs), [terminal proxy](../../src/terminal_ws.rs) and [Studio tests](../../ui-src/tests/studio.spec.ts) cover split watch and takeover controls. | A control lease alone does not enable browser input. Verify live handback, disconnect and recovery with each backend. |
| 02 | [Dispatch](../../src/dispatch.rs) records admitted envelopes. [Pattern tests](../../tests/orchestration_pipeline.rs) exercise reducers and gates. [Loop execution](../../src/loop_runner.rs) shares the budget check and still runs explicit commands. | Trace one immutable envelope through the external coordinator, lease, launch, stage gates and terminal receipt. Exercise interruption at each durable boundary. |
| 03 | [Catalog and CI tests](../../tests/catalog_telemetry_ci.rs) cover inventory, billing and workflow runs. [Spec 26 tests](../../tests/spec26_generic_skills_projects.rs) cover remote skill aggregation and incomplete coverage. | Check source coverage before interpreting zero activity. The CLI offers `ci status`. Use `KEEL_GH_BILLING_TOKEN` for billing. The proposed `ci auth init` command is absent. |
| 04 | [Native quotas](../../src/quota_native.rs) and [worktree tests](../../tests/consolidation_worktree.rs) cover provider probes, conflict checks and migration. | Verify mobile client pins, tool retirement, tracing rollout and method kit changes separately. The optional Studio link does not manage client versions. |
| 05 | [Studio](../../ui-src/src/views/Method.tsx), [admission checks](../../tests/admission_enforcement.rs), and [worker freshness checks](../../tests/worker_freshness.rs) cover the implemented January v1 scope. Store and view tests cover stale and partial rosters. | The complete interruption and restart matrix for review and branch advancement remains open. |
| 06 | The [pilot](../pilot-v01.md) records one pair. [Method impact](../method-impact.md) displays supplied results. | The proposed multi-case study and full release checklist lack completion evidence. |
| 07 | [Offline planning](../../tests/experiment_plan.rs) validates pinned cases without dispatch. | The separate [spec 41 runner](../../src/experiment_runner.rs) requires an execution case and explicit apply. Spec 07 grants no execution authority. |
| 08 | The [local preflight](08-design-records.md#local-preflight) checks a selected proposal. CI checks the index. | Review scope and ordering in every architecture change. |
| 09 | The [local reader](../../src/fleet_freshness.rs) serves [Workers → Fleet freshness](../../ui-src/src/views/Freshness.tsx) through `GET /api/fleet-freshness`. [Studio tests](../../ui-src/src/views/Freshness.test.tsx) cover filtering and timing. | Verify producer exports on operating hosts. Keel does not collect or sync checkouts. |
| 10 | The [offline retrieval study](10-advisor-retrieval.md) compares disabled, keyword, SQLite and local word-vector lookup on synthetic notes. | Hosted evaluation has separate scope in spec 11. No runtime integration approved. |
| 11 | The [hosted comparison](11-hosted-advisor-benchmark.md) and its offline replay cover two embedding models and hybrid search. | Validate on unseen examples before choosing a threshold. No live advisor integration approved. |
| 12 | The [snapshot reader](../../src/method/proposals.rs) validates local PAK reports. The [Studio inspector](../../ui-src/src/views/Proposals.tsx) shows approval and transfer separately. | Refresh with PAK after changes. Verify on each host before relying on shared storage. |
| 13 | The [synthetic grouping pilot](13-review-grouping.md) compares local and hosted results with blind agent judgments. | Verify reviewer effort separately before considering adoption. |
| 14 | [Offline planner](../../src/benchmark.rs) and [scorecard](../../src/benchmark/score.rs) replay the [worked example](../model-benchmark-example.md). [Tests](../../tests/benchmark.rs) cover missing evidence, identity changes and a [decision shared with spec 07](../model-benchmark-example.md#compare-one-decision-across-both-plans). | Live execution, trusted receipts, Studio integration and routing remain outside this scope. |
| 15 | [Admission tests](../../tests/admission_enforcement.rs) cover pressure holds, stop flags and launch refusals. Governor and advisor unit tests cover effective admission across external stop and resume changes. | Live pressure experiments require separate approval. |
| 16 | The [reader](../../src/fleet_freshness.rs) validates recorded handoffs and maps producer reasons to display labels. [Studio tests](../../ui-src/src/views/Freshness.test.tsx) cover legacy observations, refused checks and refresh failures. The [browser test](../../ui-src/tests/studio.spec.ts) opens full revisions by keyboard and touch. | Verify exports from deployed producers on operating hosts. |
| 17 | [Memory diagnostics](17-memory-diagnostics.md) and [MCP tests](../../tests/hooks_mcp_init.rs) cover attribution, bounded reads and redaction. | Coverage depends on host evidence. |
| 18 | [Fleet comparison](../../tests/fleet_compare.rs) checks supplied evidence offline. | Remote collection and automatic reconciliation remain outside scope. |
| 19 | [Proposal tests](../../tests/proposals.rs) cover hash checks, approval grants, application and rollback. | The lifecycle applies to isolated local targets. |
| 20 | [Governor calibration](../../src/governor.rs), [router admission](../../src/router.rs), [bounded housekeep](../../src/housekeep.rs), and [`keel_housekeep` MCP](../../src/mcp.rs) implement cold-swap vs active-pressure calibration, opt-in throttled `Yellow` admission, Tier 0/1/2 housekeeping, and `CR-002` redaction, verified in [housekeep tests](../../tests/housekeep.rs). [Launch tests](../../tests/admission_enforcement.rs) cover `keel run` exit codes and retrying a refused worker plan. | Monitor opt-in `yellow_max_background_workers` behavior and Tier 1 cache/worktree reclaim across operating hosts. |
| 21 | [Spec 21](21-sidecar-and-adapter-version-sync.md), [component.rs](../../src/component.rs), [schema.rs](../../src/schema.rs), and [spec21_component_sync.rs](../../tests/spec21_component_sync.rs) implement `components.lock` v2, `source_override`, `upstream`/`fork` origin drift checks, adapter alignment, and `--execute --plan-hash` safety preflight + owner delegation. | Verify live multi-host owner delegation across operating hosts using `--execute --plan-hash` after dry-run preview. |
| 22 | The [CLI](../../src/main.rs) implements [Spec 22](22-vocabulary-simplification.md) Steps 1 and 2. [Alias tests](../../tests/spec22_cli_aliases.rs) cover `cleanup`, `inbox` and `skill-review`. [Day-0 tests](../../tests/cli_day0_ux.rs) cover the dashboard, nine-command help, `help-all` and user config discovery. | Step 3 (`schema_version: "3"` dual-read config migration) remains deferred until external v2 manifest adoption warrants it. |
| 23 | [Onboarding tests](../../tests/spec23_fleet_onboarding.rs) cover discovery, SSH trust and loopback controls. [Deployment tests](../../tests/spec25_workers_glass_deploy.rs) cover release verification. | Verify the published archives and signatures separately. |
| 24 | [Recovery tests](../../tests/spec24_recovery_remediation.rs) cover quota, diagnostics, reclamation and guarded remediation. | Check the selected host and preview before applying changes. |
| 25 | [Setup Hub](../../tests/spec25_setup_hub.rs) and [worker tests](../../tests/spec25_workers_glass_deploy.rs) cover setup, session handoff and deployment. | Live handoff depends on the installed backend. |
| 26 | [Discovery tests](../../tests/spec26_generic_skills_projects.rs) cover multiple profiles, remote samples and partial coverage. | Missing samples cannot establish inactivity. |
| 27 | Studio includes [InfoTip tests](../../ui-src/src/components/InfoTip.test.tsx) and the [activity timeline](../../ui-src/src/components/ActivityTimeline.tsx). | Check both themes when changing the interface. |
| 28 | The [install skill](../../SKILL.md), [quick start](../../README.md) and [pilot report](../pilot-v01.md) ship together. | Verify the raw skill URL after publishing the standalone export. |
| 29 | The [macOS companion](../../macos-tray/README.md) includes Swift source and a disk image builder. | Build and test on macOS. |
| 30 | [Share tests](../../tests/spec30_report_share.rs) cover Markdown, JSON and SVG cards. | The separate product site and its hosted skill need independent verification. |
| 31 | The [README](../../README.md) embeds the Overview and Workers walkthroughs. | The poster does not verify the external launch video or contact sheet. |
| 32 | [trace_backends.rs](../../src/trace_backends.rs), [traces.rs](../../src/traces.rs), [tracing.rs](../../src/tracing.rs), [reconcile.rs](../../src/reconcile.rs), [setup_hub.rs](../../src/setup_hub.rs), and [spec32_tracing_backends.rs](../../tests/spec32_tracing_backends.rs) implement 3-tier tracing backends, Day-0 local stories, alternating loop detection, and backend-specific exporters/reconciliation. | Remote SSH `keel-hub` inventories report `unavailable` until a dedicated remote trace-reading API is added; external backend suites use deterministic fixtures. |
| 33 | [backpass.rs](../../src/backpass.rs), [ratchet.rs](../../src/ratchet.rs), [actions.rs](../../src/actions.rs), [Flows.tsx](../../ui-src/src/views/Flows.tsx), [Method.tsx](../../ui-src/src/views/Method.tsx), and [spec33_retro_ratchet.rs](../../tests/spec33_retro_ratchet.rs) implement `keel retro` (+ `backpass` aliases), 5-harness datasets, `retro.pin_trace`, `retro.dataset`, SHA-256 digest inspection, and skill-to-trace attribution. | Verify live multi-host pin syncing across external OTLP stores after field rollout. |
| 34 | [README.md](../../README.md), [SKILL.md](../../SKILL.md), and [docs/assets/](../assets/) include public-safe Studio GIF walkthroughs (`flows-tracing-retro.gif`, `method-skill-health.gif`) and `launch-video-poster.png`, verified by `test_standalone_links.py` and `public_tree`. | Verify the separate product site independently. |
| 35 | [Security tests](../../tests/spec35_security_layer.rs) cover scan findings, sensor checks and user schedules. | Verify scheduling on the target platform. |
| 36 | [Method Pack and demo tests](../../tests/spec36_method_pack_demo.rs) cover budgets, guarded writes and synthetic data. | Demo data cannot establish live fleet health. |
| 37 | [Phase 1 tests](../../tests/spec37_tailscale_phase1.rs) cover peer status and host key checks. | Later Tailscale extensions remain out of scope. |
| 38 | The [profile policy](../../src/profile_sync.rs), [fleet planner](../../src/fleet_sync.rs) and [MCP tool](../../src/mcp.rs) share a snapshot. [Integration tests](../../tests/spec38_harness_profile_sync.rs) cover local and simulated SSH hosts. | Verify interoperability on real machines before fleet rollout. |
| 39 | [Action tests](../../tests/spec39_human_actions.rs) cover tiers, doctor and guarded setup actions. [Studio cache tests](../../src/ui.rs) cover external stop and resume without discarding cached resource evidence. | Review the plan before confirming a change. |
| 40 | [Lifecycle tests](../../tests/spec40_lifecycle_and_read.rs) and [MCP write tests](../../tests/spec40_mcp_write.rs) cover oversight, pending proposals and single-use grants. | Check `tools/list` on the installed server. |
| 41 | [Runner tests](../../tests/spec41_experiment_runner.rs) cover isolated attempts, verification, budgets and scoring. | Live trials require separate authorization. |
| 42 | Studio uses [BrandMark](../../ui-src/src/components/BrandMark.tsx) and [shared icons](../../ui-src/src/components/icons.tsx). | Check accessibility and contrast when adding icons. |
| 45 | Spec 45 / ADR-0046 AC-1 through AC-10 implemented: K12 percentage/fraction contract ([MethodEvidence.tsx](../../ui-src/src/views/MethodEvidence.tsx), [MethodEvidence.test.tsx](../../ui-src/src/views/MethodEvidence.test.tsx)), structured `TelemetryCoverage` ([telemetry.rs](../../src/method/telemetry.rs), [method.rs](../../src/method.rs)), unified L0 budget (`100` lines / `12 KiB`) ([method_pack.rs](../../src/method_pack.rs), [coordinators.rs](../../src/coordinators.rs), [ratchet.rs](../../src/ratchet.rs), [model.ts](../../ui-src/src/console/model.ts)), demo provenance/guard role ([demo_seed.rs](../../src/demo_seed.rs), [Strip.tsx](../../ui-src/src/components/Strip.tsx)), non-silent error states ([MethodHealth.tsx](../../ui-src/src/views/MethodHealth.tsx), [store.tsx](../../ui-src/src/console/store.tsx)), open-set L2 harnesses ([MethodMemory.tsx](../../ui-src/src/views/MethodMemory.tsx)), triage strip and `/api/actions` gating ([Method.tsx](../../ui-src/src/views/Method.tsx), [actions.ts](../../ui-src/src/console/actions.ts)), and unit/component tests ([MethodV1.test.tsx](../../ui-src/src/views/MethodV1.test.tsx)). | Verify live multi-host browser rendering and unreachable-host probes on operating fleets separately. |
| 46 | P1–P3 implemented in [notifications/](../../src/notifications/), [notify_cli.rs](../../src/notify_cli.rs), [schema.rs](../../src/schema.rs), [init.rs](../../src/init.rs), [watch.rs](../../src/watch.rs), [jobs.rs](../../src/jobs.rs), [schedule.rs](../../src/schedule.rs), [ui.rs](../../src/ui.rs), [actions.rs](../../src/actions.rs), and [Notifications.tsx](../../ui-src/src/components/Notifications.tsx); verified offline by [spec46_notifications.rs](../../tests/spec46_notifications.rs) and [Notifications.test.tsx](../../ui-src/src/components/Notifications.test.tsx). | Live acceptance checks (macOS `terminal-notifier`/`osascript`, Linux `notify-send` + headless SSH skip, live HTTPS webhook, and dark/light `1440×900` browser pass) remain. |
| 47 | The [Context Hub module](../../src/context_hub.rs) backs `keel context-hub` and `/api/context-hub/*`. [Acceptance tests](../../tests/spec47_context_hub.rs) cover validation, preview, grants and delivery on portable fixtures. | Pilot on real hub and member checkouts and record one approved agent run before calling the pilot complete. |
