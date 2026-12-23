# 43 · Overview page v1

Status — Approved for implementation; page acceptance pending.

Owner — Captain. Baseline — `c0c5c52`. Governing decision —
ADR-0044.
Approval — the captain's Overview implementation request, 2026-12-21,
including amber workers, K03, dual-mode testing and no publication.

## Problem and scope

Overview must tell the operator what needs input and whether the available
machine evidence supports new work. A worker waiting for input must never
coexist with an affirmative “All clear” headline.

Keep the existing layout, tokens, evidence store, shared headline selector,
host cards, setup guide and guarded actions. Reuse Specs
[27](27-studio-quiet-craft-and-less-text.md),
[39](39-human-action-tiers-and-studio-actions.md) and
[40](40-agent-os-oversight.md). Do not redesign other pages or create new
backend protocols in this change.

```text
Existing API evidence → store → shared headline and attention queue
                                      ↓
                      Overview cells, host cards and links
                                      ↓
                      existing inspectors and guarded plans
```

Takeaway: counts and actions must refer to the same observed entities.

## Reconciliation of the three drafts

The Claude, Codex and Antigravity drafts are inputs, not three parallel
contracts. This document replaces their proposed Spec 43 text.

| Topic | Canonical decision and rationale |
| --- | --- |
| Workers colour | Per Spec 44 OQ-1 and ADR-0045, keep `warn` for needs-captain or matched open decisions. Pure waiting (tool/model I/O) is neutral, including mixed rosters. Preserve existing all-unknown failure behavior. Codex's proposed all-unknown amber change is not adopted. |
| Stop priority | An observed stop outranks loading, setup and decisions. Codex's precedence prevents setup or refresh from hiding a known stop. |
| Stop scope | A hub stop blocks dispatch from that hub. It does not establish that independently running remote workers stopped. Do not badge every remote host stopped from a local flag. |
| Colour during stop | Suppress affirmative green on Overview; retain observed activity and resource numbers. Keep worker attention amber. |
| Freshness | Honour existing stale flags, retained-response failure, partial coverage and disconnected snapshots. Label timestamps by source and UTC. Do not choose between incompatible proposed 15/60/120-second budgets without a producer contract. |
| Network | Preserve the existing 180-second age and 60-second future-skew boundaries. Include every declared machine and all existing core checks. Load network for multi-machine Overview independently of rail expansion. |
| Sync | Use Antigravity's compact Machines-header action and the existing guarded `fleet.sync` plan. Do not add a seventh cell or invent an “In sync” projection. |
| Doctor | Keep readiness results visible when checks fail. Describe them as resource checks; full doctor results remain in the existing inspector. |
| Verification | Both single-machine and multi-machine automated suites must pass. Live integration evidence remains a separate mandatory page sign-off gate; mocks cannot satisfy it. |

The drafts' different case counts are not additive requirements. The matrices
below consolidate equivalent risks and preserve the distinct live checks.

## Required behavior

### K03: worker attention

Use the existing worker-to-decision identity matcher (host plus PID, stable
worker ID, or loop identity). Count each needs-captain worker once. A matching
actionable decision already represents that worker; do not add a second item.
Unrelated decisions remain separate. A worker-only request links to Workers;
a matching decision links to Decisions. Mixed queues expose both destinations.

Fresh worker resolution removes its worker-only contribution. Resolving a
decision alone does not hide a worker still asking for input. A stale retained
roster or decision response is not evidence of resolution. Factory filtering
must use the existing factory predicate. Shared headline consumers and the
Decisions page must not disagree about the queue.

### Headline and summary cells

- An observed local stop (`paused`, `block_new`, `pause_dispatch`, or
  `governor.stopped`) produces a red stop headline and stopped Capacity.
  Revoke-L3 alone means autonomous actions are restricted, not dispatch stopped.
- Stop details show the reason and `keel stop --clear`. Resource readings
  remain visible. A stop alone must not produce a memory-recovery action.
- Needs you counts worker requests plus existing decisions and proposals.
  Urgent decisions retain their existing red contract. Worker requests are amber.
- Machines, Capacity and Needs you cannot assert green from stale evidence.
  Missing evidence is unknown, not a successful zero. Disconnected views say
  snapshot. Never call the newest network receipt a fleet update time.
- Workers show observed active, waiting, needs-you and unknown counts.
  Partial scans name unavailable hosts. Retained counts say stale. Failed host
  scans cannot fall back silently to metrics-derived worker counts.
- Network includes configured hosts missing a receipt. Core failures
  (`gateway`, `gateway_mtu`, `ipv4`, `dns`, `https4`, `udp`) are red;
  relay, stale and partial coverage are amber. Activity is accent, not green.
- Stale-only quota is “Old readings”, never green “Available”.
- Remote active memory pressure affects the shared headline and Capacity,
  consistently with the host card. Cold swap remains diagnostic.
- Host cards retain keyboard activation and child-button isolation. Missing
  resource limits retain raw values and say “Limits not configured”.
- Setup checks remain visible after RED results. Setup cannot hide a stop.
- Multi-machine Overview exposes Add machine, Open Floor and Sync fleet.
  Sync opens the existing plan; it never auto-confirms or claims success.

### Boundaries and dependencies

The separate admission-state change owns backend effective admission, warm-cache stop overlays and
fail-closed control reads. This change consumes its additive fields without
copying its Rust work. The worker-freshness change owns worker producer timestamps and coverage.
This change preserves retained-response staleness in the store and keeps amber
where that draft proposes red.

Uniform observation timestamps, automatic age expiry, remote control
observations, external-control event production and a durable sync-status
projection remain backend integration work. No fabricated timestamps,
remote-stop acknowledgement or sync success may stand in for those producers.
Their missing live evidence keeps full page sign-off open.

## Automated single-machine matrix

Tests live in `ui-src/src/views/Overview.test.tsx` and existing shared-selector,
store, Decisions, onboarding and worker suites. Use deterministic fixtures and
controlled clocks. Preserve existing cold-swap, permission, proposal, keyboard,
Day-0 and sparkbar assertions.

| ID | Setup and action | Expected result |
| --- | --- | --- |
| SM-01 | Fresh healthy configured host, then missing core evidence | Clear only for complete evidence; unknown never green success |
| SM-02 | Worker-only request; matching decision; unrelated decision | One worker contribution; matching decision deduplicated; correct navigation |
| SM-03 | Resolve worker, resolve decision independently, then both | Request clears only when neither source still requires input |
| SM-04 | Working plus captain request; legacy waiting; all unknown | Captain requests amber, pure waiting neutral, activity accent, existing unknown contract retained |
| SM-05 | Pause, block-new, alias, effective-governor stop; clear | Stop outranks loading/setup; zero green; reason and recovery instructions; clear restores resource verdict |
| SM-06 | Revoke-L3 without stop | Restricted warning, no false dispatch stop |
| SM-07 | Failed retained worker/decision refresh, stale payload, disconnected | Historical counts labelled; no All clear or green empty queue |
| SM-08 | RED readiness and missing resource limits | Results remain visible; raw values retained; limits explicitly unknown |
| SM-09 | Stale-only quota and source timestamps | No Available green; source-qualified UTC time |
| SM-10 | Keyboard and nested recovery controls | Correct host opens once; child action does not open parent |

## Automated multi-machine matrix

Use `workstation-a` and `node-b`; equal PIDs must remain distinct by host.

| ID | Setup and action | Expected result |
| --- | --- | --- |
| MM-01 | Two healthy hosts; add a declared but unmeasured host | Both cards and multi-machine controls; missing observation prevents clear |
| MM-02 | Workers on both hosts; remote captain request with matching/unrelated decisions | Correct aggregate, amber cell, host-qualified identity and navigation |
| MM-03 | Remote unavailable worker scan, including metrics worker fallback | Named partial coverage, no fabricated zero or current fallback |
| MM-04 | Remote offline, active pressure and disk critical | Headline/card/Capacity agree; no contradictory local spawn-permission note |
| MM-05 | Missing, stale, relayed and failing network receipts | Declared denominator; truthful tone and named failure; collapsed rail fetches network |
| MM-06 | Local stop with healthy remote host, then clear | Stop stays dominant; remote activity remains; no claim remote processes stopped |
| MM-07 | Select Sync fleet | Exactly one existing plan invocation, no confirm |
| MM-08 | Select remote timeline worker and keyboard host card | Correct host-qualified worker and machine action |

## Live integration acceptance (not replaceable by fixtures)

Run on isolated, explicitly authorised test machines with generic host IDs.
Record revision, platform, API observations and receipts for each case.

1. Single machine: real worker input/resolution, stop/clear with warm caches,
   failed refresh/recovery, Day-0 preview/cancel/confirm, desktop and narrow
   layouts in both themes.
2. Multiple machines: add a real second host; observe workers on both; verify
   equal-PID identity, remote input and resolution, failed scan/reconnect,
   remote resource pressure and stale network receipts.
3. Preview sync, cancel, then explicitly apply in test destinations. Verify
   per-host results and failures without asserting rollback or fresh agreement
   from an old receipt.
4. Verify local-only, remote-only and combined stops once remote evidence is
   available. Clear one machine at a time; never infer a fleet acknowledgement.

## Verification evidence

See the [candidate verification receipt](../overview-v1-verification.md) for
executed gates, exact mode counts, overlap and remaining live acceptance.

## Definition of Done

Both automated mode matrices and the complete frontend gate must pass before
claiming implementation verification. Run record checks, typecheck, Vitest,
lint and the production build. Rebuild `ui-dist`. Run focused Rust tests only
if Rust changes. Record actual counts and failures in the verification receipt.

**Do not check off Overview v1 until both single-machine and multi-machine
live acceptance also pass and the captain records sign-off.** Backend gaps,
unavailable test hosts and unrun checks remain explicit, never passing cases.
Do not begin another page as part of this task.

## Playbooks followed

`apply-playbooks v2`: use repository-owned pinned checks and deterministic
behavior tests. Apply consumer-boundary freshness and completeness checks;
no new telemetry pipeline or alerting policy is introduced. Preserve existing
assertions except the source-qualified timestamp wording required above.
Playbook updates proposed: None.
