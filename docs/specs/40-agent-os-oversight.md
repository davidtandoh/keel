# Spec 40: Keel as an Agent OS (Fleet Oversight)

- **Linked ADR:** ADR-0041
- **Status:** Implemented
- **Approved:** 2026-12-17

Re-homed and updated from the earlier Dec 14 draft (PR #169) to build cleanly
on Specs 23–39 and Studio Waves 0–4. Approved by the owner on 2026-12-17
including Read, Propose, and Act MCP bands.

## Purpose

Keel is the fleet's **agent OS**: a calm oversight layer spanning coding
agents, session managers, skill packs, trace stores, security sensors, and
machines. It answers one core question for both humans (Studio) and agents
(MCP):

> What is running where, on which project, with which skills and traces, and is
> the fleet healthy enough to keep going?

Machine readiness (`keel governor`, Specs 15 and 20) is the load-bearing proof
that oversight works under pressure, not the whole product.

## Baseline Already Shipped (Specs 23–39 & Studio Waves 0–4)

This proposal builds directly on capabilities already merged to `main`:

- **Cross-host skill telemetry & discovery** (Spec 26)
- **Tracing & Retro** as first-class surfaces with Day-0 local stories, loop
  detection, and multi-backend support (Specs 32–34, Studio Wave 1)
- **Security layer** with local posture scan, opt-in watchdog, and OSS sensor
  recipes (Spec 35)
- **Composable Method Pack & Studio polish** across all workspaces (Specs
  36–37, Studio Waves 2–3)
- **Read-only cross-machine profile sync planning** including
  `keel_fleet_sync_plan` MCP (Spec 38)
- **Three-tier Human Action Model** (`immediate` / `preview` / `confirm`) and
  Tier A Studio actions (`GET /api/doctor`, `fleet.init`, `catalog.init`,
  `tracing.auth_init`) (Spec 39)

## Naming & Framing Decisions

- Keep **Method** named **Method** (owner decision, 2026-12-17), since it
  houses Skills, Method Pack, Retro, and Experiments together.
- Keep `Tracing`, `Projects`, `Workers`, `Decisions`, `Machines`, `Network`,
  `Floor`, and `Security` as established in Studio Waves 0–4.
- Retire leftover user-facing **Rung** prose in docs (`ADOPTION.md`,
  `docs/context.md`, README) in favor of plain setup levels, while keeping the
  `rung` config key intact for v2 compatibility.

## Scope

### 1. Richer Worker Lifecycle States

Current worker discovery collapses activity to `working | idle`. Extend the
worker roster schema and Studio/MCP projections to represent explicit lifecycle
states while failing closed on incomplete evidence:

| State | Meaning |
|---|---|
| `starting` | Process or session claimed; not yet producing work |
| `working` | Actively executing tools or generating output |
| `waiting` | Blocked on tool, model, or external I/O |
| `needs_captain` | Waiting on human approval, decision, or takeover |
| `recovering` | Takeover, handback, or restart in progress |
| `stopping` | Graceful shutdown or idle timeout in progress |
| `stopped` | Terminal or reaped |
| `unknown` | Probe incomplete; fail closed for automated dispatch |

### 2. Three-Band MCP Oversight Growth

The [MCP registry](../cli-reference.md#model-context-protocol-mcp) combines
diagnostics, oversight, proposals and actions. The three bands have different
permissions.

1. **Read band (close oversight map gaps):**
   - `keel_projects`: list and inspect workspace projects, catalog status, and
     health scores.
   - `keel_skills`: cross-host skill inventory with live / dormant / unused
     coverage breakdown.
   - `keel_workers` (enriched): include worker lifecycle state, project, and
     host while keeping output redacted.
   - `keel_traces_list` / `keel_traces_show`: redacted trace list and run
     story projection matching Studio Tracing.
   - `keel_health_summary`: composed fleet health report combining host
     metrics, readiness, open decisions, security posture, and drift.
2. **Propose band (no auto-apply):**
   - Allow agents to submit structured change proposals (housekeep Tier 2,
     skill/method updates, decision recommendations) into the existing
     Proposals / Decisions queues.
   - Proposals never execute themselves; they require explicit owner approval
     via Studio or CLI single-use grants (Spec 19).
3. **Act band (guarded, aligned with Spec 39):**
   - Expose narrow mutators mapped to Spec 39's `tier` (`immediate` /
     `preview` / `confirm`) and dry-run-by-default preview model.
   - Gate mutating actions on Spec 15/20 machine readiness (`red` / `unknown`
     blocks background work).
   - Require explicit single-use grant or plan confirmation for apply, emit
     structured JSON receipts, and never expose raw shell execution,
     credentials, or unredacted transcripts.

### 3. Oversight-First Product Copy

Update top-level README and onboarding docs so first-time readers see the full
oversight loop (Projects, Workers, Method, Tracing, Security, Health) first,
followed by machine readiness (`keel governor`) as proof under load.

## Delivery order

| Slice | Deliverable |
|---|---|
| 1 | Copy alignment: oversight-first README/docs and retiring leftover user-facing `Rung` prose |
| 2 | MCP Read band: `keel_projects`, `keel_skills`, enriched `keel_workers`, `keel_traces_*`, `keel_health_summary` |
| 3 | Worker lifecycle enum in probe, API, MCP, and Studio Workers UI (fail-closed `unknown`) |
| 4 | MCP Propose band wired into Proposals / Decisions queues (zero auto-apply) |
| 5 | MCP Act band with Spec 39 tier metadata, dry-run default, readiness gates, and structured receipts |

## Acceptance criteria

1. README and onboarding docs frame Keel around fleet oversight with machine
   readiness as proof under load, and remove leftover user-facing `Rung` copy.
2. Studio keeps **Method** named **Method**.
3. MCP Read band exposes bounded, redacted projections for Projects, Skills,
   enriched Workers, Traces, and composed System Health.
4. Worker API and UI support the lifecycle enum with fail-closed `unknown`.
5. MCP Propose never auto-applies; MCP Act defaults to preview, enforces
   readiness gates and single-use grants, and emits secret-free JSON receipts.
6. Zero private estate identifiers in specs, code, tests, or screenshots.
