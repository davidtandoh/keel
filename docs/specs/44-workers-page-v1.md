# 44 · Workers page v1

Status — Approved (captain approved 2026-12-21).

Owner — Captain. Baseline — `c0c5c52` (plus read-only alignment with
Overview v1 on `keel-ui/overview-v1-impl` commit `49422e0` and the draft
admission-state change; the worker-freshness change was not available locally).
Governing ADR — ADR-0045.
Related specs — [Spec 25](25-workers-glass-and-setup-hub.md),
[Spec 27](27-studio-quiet-craft-and-less-text.md),
[Spec 39](39-human-action-tiers-and-studio-actions.md),
[Spec 40](40-agent-os-oversight.md), and Overview v1 (Spec 43 on
`keel-ui/overview-v1-impl`).

## Purpose and scope

Workers v1 is the single-machine and multi-machine surface for observing live
agents, triaging requests that need the captain, inspecting activity and diffs,
answering structured worker decisions, and launching or controlling work
through explicit guards.

This specification defines the audit baseline, required behaviour, amber
needs-input alignment with Overview v1 (K03), multi-machine honesty rules,
accessibility contract, acceptance criteria, and dual-mode test plan. It does
not authorise UI, backend, test, or bundle edits until the captain approves
this spec and ADR-0045.

```text
API evidence (/api/workers, /api/decisions, /api/loops, /api/factories,
              /api/shell, /api/status, /api/control, /api/jobs,
              /api/auth/session, /api/workers/activity, /api/events)
                                ↓
      store (useEvidence + retained stale flags + SSE status)
                                ↓
   shared selectors (needsYouQueue, workerDecision / decisionFor,
                     attentionLanes, machinesByUrgency, scopedWorkers)
                                ↓
   Workers view (filters, lanes, machine groups, rows, empty/error states)
      ├── WorkerDetail & shared WorkerPane (decision card, control bar,
      │     nudge receipt, Activity/Diffs/Terminal, Details/CliAttach)
      ├── StartWorker drawer (job.dispatch plan → confirm)
      ├── Milestones (StagePipeline) & WorkerShortcuts dialog
      └── WorkerDock handoff (pinned workers across pages)
```

Takeaway: Overview v1, Workers v1, Decisions, and the Worker Dock must agree on
which workers need the captain, which hosts are incomplete or stale, and which
actions are actually wired.

### Compatibility boundaries

- **Overview v1 (Spec 43, `keel-ui/overview-v1-impl` commit `49422e0`,
  unmerged):** Introduces K03 worker attention deduplication in
  `needsYouQueue()`, sets `stale: true` on retained `workers` snapshots in
  `store.tsx`, adds `stopped` / `restricted` headlines, and changes
  `Workers.tsx:629` to subtract `matched` from `queue.decisionCount`. Workers
  v1 builds on those changes once merged and closes the remaining parity gaps
  listed in G-01 and G-02.
- **Admission-state change (draft, unmerged):** Adds fail-closed
  `control::admission_state()`, `governor.stopped`, and
  `governor.resource_admission` so warm caches reflect external emergency stops.
  Workers v1 consumes `control` flags and additive `governor.stopped` when
  present, without depending on unmerged backend behaviour.
- **Worker-freshness change (draft, not available locally):** Pending backend work
  for producer observation timestamps and roster coverage metadata. Because
  that draft could not be inspected locally, Workers v1 specifies the
  baseline fallback (`cached`, `probe_duration_ms`, client-retained `stale`,
  and SSE `connected`) and accepts additive `observed_utc` / per-host freshness
  fields once that change lands. Never fabricate observation timestamps client-side.
- **Notifications v1 (parallel lane):** Workers v1 does not design notification
  transport, routing, or preferences. It exposes only the read-only interface
  defined in [Notifications v1 interface boundary](#notifications-v1-interface-boundary).

## Current-state audit

### Shipped baseline already on `origin/main` (`c0c5c52`)

- **Backend:** Bounded worker roster probe (`keel/src/workers.rs`,
  `keel/src/workers_probe.py`, `keel/src/worker_activity_probe.py`) with
  `MAX_WORKERS = 32`, 4 s `PROBE_SECONDS` deadline, secret scrubbing, Spec 40
  `LifecycleState` enum, Spec 25 glass enrichment (`rex`, `omnigent`, `herdr`,
  `tmux`, `cli`), and `GET /api/workers` (15 s `STATUS_TTL`),
  `GET /api/workers/activity` (2 s cache, single concurrency slot),
  `GET /api/workers/{id}/terminal` (RFC 6455 Watch-First proxy), and
  `POST /api/workers/{id}/{takeover,handback,nudge}` (`keel/src/ui.rs`).
- **Frontend:** Attention lanes (`attentionLanes.ts`), flat and grouped-by-machine
  tables (`Workers.tsx`, `workers.css`), responsive split/full-width
  `WorkerDetail.tsx`, shared `WorkerPane.tsx` reused by `WorkerDock.tsx`,
  inline structured `DecisionCard` (`inspectors.tsx`, `decisionContract.ts`),
  honest `useNudgeSender` delivery receipt machine (`nudge.ts`, `kit.tsx`),
  `StartWorker.tsx` (`job.dispatch` preview), `StagePipeline.tsx`,
  `WorkerShortcuts.tsx`, and shape-coded `StateGlyph` (`kit.tsx`).
- **Tests on baseline:** Vitest (`Workers.test.tsx`, `WorkerDetail.test.tsx`,
  `WorkerDetailDecision.test.tsx`, `attentionLanes.test.ts`), Playwright
  (`workers-detail.spec.ts`, `workers-decision.spec.ts`,
  `overview-workers.spec.ts` with `fixtures/workers.ts`), and Rust
  (`keel/tests/v4_workers.rs`, `keel/tests/spec25_workers_glass_deploy.rs`).

### Gaps found

All `file:line` references are verified on `c0c5c52` unless explicitly marked
`overview-v1-impl`.

| ID | Severity | Mode | Location (`file:line`) | Gap |
| --- | --- | --- | --- | --- |
| G-01a | Blocker | Both | `keel/ui-src/src/console/headline.ts:340-358` | On `origin/main`, `needsYouQueue()` omits decisionless `needs_captain` workers (addressed by K03 on unmerged `keel-ui/overview-v1-impl`). |
| G-01b | Blocker | Both | `keel/ui-src/src/views/attentionLanes.ts:116-135`, `keel/ui-src/src/console/inspectors.tsx:1995-2026`, `keel/ui-src/src/components/WorkerPane.tsx:170-178` | `decisionFor()` matches bare-PID `worker_ref: { host, worker_id: "<pid>" }`, while `workerDecision()` (used by `needsYouQueue()` and `openDecision()`) does not. A bare-PID `worker_ref` decision renders on the Workers row, fails to open in `WorkerDetail`, and double-counts on Overview v1. |
| G-01c | High | Both | `keel/ui-src/src/views/Workers.tsx:168-198`, `keel/ui-src/src/console/model.ts:1128-1151` | Factory scope drift: `scopedWorkers()` matches `project`, `worktree`, or `branch`, whereas `inFactory()` (used by `needsYouQueue()`) matches only `factory` or `project`. |
| G-01d | High | Both | `keel/ui-src/src/views/Workers.tsx:608`, `keel/ui-src/src/components/WorkerPane.tsx:175`, `keel/ui-src/src/console/headline.ts` (`overview-v1-impl`) | Overview v1's `needsYouQueue()` passes `undefined` for `milestone` instead of `c.leases?.[workerKey(w)]?.milestone`, whereas `Workers.tsx` and `WorkerPane.tsx` pass the lease milestone. |
| G-01e | High | Both | `keel/ui-src/src/views/Workers.tsx:625-632` | `elsewhere` subtracts filtered-lane `matched` decisions from fleet-wide `queue.count` (`queue.decisionCount` on Overview v1), inflating `"N more in Decisions"` whenever Workers is filtered to `Working`, a machine, or a harness. |
| G-02a | Blocker | Both | `keel/ui-src/src/console/store.tsx:520-528,556`, `keel/ui-src/src/views/Workers.tsx:836-905` | On `origin/main`, `store.tsx:556` retains `settledWorkersRef.current` on refresh failure without setting `stale: true` (added on unmerged Overview v1). Even when `workers.stale === true` is set, `Workers.tsx:874-905` checks it only when `rowCount === 0`; a non-empty stale roster shows no stale banner or warning. |
| G-02b | Blocker | Both | `keel/src/ui.rs:510-519,611-635`, `keel/ui-src/src/views/Workers.tsx:836-855` | Disconnected SSE (`c.connected === false`) shows no snapshot notice inside Workers or `WorkerDetail`. Backend `Snapshots::workers` (15 s `STATUS_TTL`) and `Snapshot::with_metadata` emit `cached` and `probe_duration_ms`, but no `observed_utc`, age, or per-host failure reason (pending the worker-freshness change). |
| G-03a | Blocker | Multi | `keel/ui-src/src/views/Workers.tsx:610-612,906-908` | Selecting an unavailable host in the `Machine` filter and clicking `Working` or `Needs you` removes `lane-needs-look` (and its `ScanRow`), yielding `rowCount === 0` and falsely rendering `"No workers on <host> right now."`. |
| G-03b | Blocker | Multi | `keel/ui-src/src/views/Workers.tsx:610-620,840-845` | Filtering by `Needs you` or `Working` hides all `ScanRow` items and removes `hosts_unavailable` from `laneSummary(lanes)`. `"Needs you · 0"` gives no warning that remote hosts failed to scan. |
| G-03c | High | Multi | `keel/ui-src/src/views/Workers.tsx:588-596` | The `Machine` dropdown only includes hosts from scanned workers plus `hosts_unavailable`, omitting declared hosts from `shell.hosts_meta` that were unmeasured or offline in `/api/status`. |
| G-03d | High | Multi | `keel/ui-src/src/views/Workers.tsx:275-280,419-439`, `keel/ui-src/src/components/PeerHealth.tsx:148-174` | `ScanRow` and `MachineGroup` conflate unreachable, offline, timed-out, and stale hosts into `"scan incomplete"`. `HostConnectionCue` still labels an offline SSH host `"SSH polling"`. |
| G-04a | High | Both | `keel/ui-src/src/views/Workers.tsx:99,836-855` | `StartWorker` is only mounted inside `EmptyRoster`. Operators cannot start another worker from Workers when one or more workers already exist. |
| G-04b | High | Both | `keel/ui-src/src/views/Workers.tsx:69-121`, `keel/src/actions.rs:1524-1536,2584-2590`, `keel/src/ui.rs:3120-3240` | Under emergency stop (`paused`, `block_new`, or `governor.stopped` from the admission-state change), `EmptyRoster` still invites `"Start one..."` and `actions.rs:1524-1536` allows planning `job.dispatch` (refusing only at confirm, line 2587). `handle_worker_control_with` does not check `ControlState` (`paused`, `block_new`, `revoke_l3`). |
| G-04c | Medium | Multi | `keel/ui-src/src/components/StartWorker.tsx:16,48`, `keel/src/actions.rs:560` | `StartWorkerForm` dispatches on the local hub only, with no scope indicator clarifying that a selected remote `Machine` filter is not the dispatch target. |
| G-05a | High | Both | `keel/src/workers.rs:56-125`, `keel/ui-src/src/model.ts:15-24,226`, `keel/ui-src/src/views/attentionLanes.ts:85,92` | `LifecycleState` has 8 states and no `failed` or `done` variant. The UI tests `/fail/i.test(worker.state)`, which never matches `workers.rs:101-104` (`working` / `idle`). |
| G-05b | Medium | Both | `keel/src/workers_probe.py:204-206`, `keel/ui-src/src/views/Workers.tsx:100-118` | `workers_probe.py:205` drops `Z`/`X` processes during roster scans, so exited/done workers vanish. `recentRuns` (finished detached jobs) renders only when the roster is empty. |
| G-05c | High | Both | `keel/ui-src/src/views/Workers.tsx:124-137,286-288,381-388,785-798`, `keel/ui-src/src/styles/views/workers.css:331-339`, `keel/ui-src/src/components/Strip.tsx:288-313` | Amber needs-input drift: `MachineGroup`'s `Needs you · N` renders in neutral `--ink` instead of amber; the `Needs you · N` filter chip has no amber cue when `> 0`; `Workers.tsx:381-388` omits the coloured status word when `namesState` is true; `Strip.tsx:288-313` counts `Needs you` inside the neutral Workers rail badge. |
| G-05d | High | Both | `keel/ui-src/src/views/Workers.tsx:127`, `keel/ui-src/src/views/attentionLanes.ts:98`, `keel/ui-src/src/views/Overview.tsx:1320` (`overview-v1-impl`) | `waiting` (tool/model I/O) is neutral `""` in Workers and placed in the `Working` lane, whereas Overview v1 colours `waitingWorkers > 0` amber (`warn`). See OQ-1. |
| G-05e | Medium | Both | `keel/src/workers_probe.py:587` | `probe_complete = False` (rendered red `unknown`) whenever `lsof`/cwd lookup fails or hits deadline, with no diagnostic reason surfaced to the operator. |
| G-06a | High | Both | `keel/src/ui.rs:2362-2364,2620-2641,3129-3133` | `POST /api/workers/{id}/nudge` returns `501 Not Implemented` (`405` in demo mode) and `/api/auth/session` never advertises `capabilities.nudge`. Live Studio hides `Nudge`, reply options, and free-text answers while tests mock it enabled. |
| G-06b | High | Both | `keel/ui-src/src/views/Workers.tsx:408-417`, `keel/ui-src/src/components/WorkerPane.tsx:931-940`, `keel/src/ui.rs:3120-3240` | `takeover` and `handback` bypass Spec 39 `/api/actions/plan` + `/api/actions/confirm` and lack `tier`/`confirm_label` metadata. `Hand back` fires immediately on click without confirmation even for loop-leased workers. |
| G-06c | High | Multi | `keel/src/ui.rs:3163-3172,3196`, `keel/ui-src/src/model.ts:415-445` | `ui.rs:3196` hardcodes `SessionBackendKind::Herdr` and returns `write_enabled: false` without `resume_command`, falling back to convenience commands that cannot guarantee exact PID attach. `TakeoverGate::for_milestone` writes the lease ledger on the hub only and does not propagate pause/takeover to remote SSH hosts. |
| G-06d | High | Both | `keel/ui-src/src/components/WorkerPane.tsx:932-960`, `keel/ui-src/src/views/Workers.tsx:409-416`, `keel/ui-src/src/App.tsx:558-563,848-895` | In read-only mode (`mode.interactive === false`), `Take control` stays enabled and pins the worker before opening a disabled modal; `Hand back` stays enabled and fails on click. A vanished/exited worker kept open in `WorkerDetail` falls back to stale `detailPick` with no exited banner and leaves control buttons clickable. |
| G-07a | Medium | Both | `keel/ui-src/src/views/Workers.tsx:836-855,901` | Total scan failure (`!scanned && !workersChecking`) leaves the sheet body blank with only `"Worker scan unavailable."` in `.sheet-head`, no `role="alert"`, no Retry button, and no CLI hint. Initial load (`!scanned && workersChecking`) shows an empty sheet body. |
| G-07b | Medium | Both | `keel/ui-src/src/views/Workers.tsx:99`, `keel/src/actions.rs:1527` | Day-0 (`config_loaded === false`) offers `Start a worker` inside `EmptyRoster`, which fails when no `fleet.yaml` exists. |
| G-07c | Medium | Both | `keel/src/ui.rs:1999-2046`, `keel/ui-src/src/components/WorkerPane.tsx:813-818` | `GET /api/workers/activity` uses a single global `worker_activity_busy` lock returning `503` under concurrent tab/dock polls and `500` when a PID exits. `WorkerPane.tsx` prints the raw error with no Retry button. |
| G-08a | Medium | Both | `keel/ui-src/src/views/Workers.tsx:360-364,876` | `aria-selected` on `<tr>` inside `<table className="worker-table">` is invalid ARIA 1.2 (requires `role="grid"` or `aria-current="true"` on a row control). |
| G-08b | Medium | Both | `keel/ui-src/src/views/WorkerDetail.tsx:29-35,105-140`, `keel/ui-src/src/views/Workers.tsx:668-705` | On narrow viewports (`< 1100 px`), switching pinned workers in `WorkerDetail` and clicking `‹ Workers` (`onClose()` with `focusSelected=false`) returns focus to the first opened row instead of the active worker. |
| G-08c | Medium | Both | `keel/ui-src/src/views/Workers.tsx:409-416,811-832`, `keel/ui-src/src/components/WorkerPane.tsx:865` | Row `Hand back` buttons lack worker identity in their accessible name. `Unpin` uses bare `Unpin ${worker.pid}` without host. `Machine` and `Harness` `<select>` controls lack visible `<label>` elements. |
| G-08d | Low | Both | `keel/ui-src/src/views/WorkerShortcuts.tsx:6-31`, `keel/ui-src/src/components/TerminalSurface.tsx:154-164` | `?` fires globally across all views even though its description says `"on Workers"` (protected by `workers-detail.spec.ts:547-551`; see OQ-6). `TerminalSurface` lacks `role="region"`/`aria-label`, `role="status"`/`aria-live="polite"`, and `type="button"` on `Reconnect`. |
| G-08e | Medium | Both | `keel/ui-src/tests/workers-detail.spec.ts` | Contrast assertions do not cover `.worker-row .worker-status .warn` or `.scan-row` on group-tinted or selected rows in dark and light themes. |
| G-09a | Medium | Multi | `keel/ui-src/src/console/inspectors.tsx:370-379,517-525` | `openHost` `"Open workers on this host"` navigates to `workers` without setting the machine filter, unlike `"Show workers on <id>"` (`showWorkersOn`). |
| G-09b | Medium | Multi | `keel/ui-src/src/components/WorkerDock.tsx:96`, `keel/ui-src/src/App.tsx:547-550` | Demo pop-out dock URL uses bare PIDs (`#dock/101,102`), which collide when two hosts share a PID. |
| G-09c | Medium | Multi | `keel/ui-src/src/model.ts:62`, `keel/ui-src/src/App.tsx:558` | Client `sessionStorage` CLI leases are keyed by `host:pid` without process start time or instance ID, risking attachment to a reused PID after restart. |

## Required behaviour

### Element inventory

| Element | Data source (endpoint / fields) | Required states and tones | Interaction contract |
| --- | --- | --- | --- |
| Filter bar | `scopedWorkers`, `shell.hosts_meta`, `status.hosts`, `workers.hosts_unavailable`, `attentionLanes` | Single row at `>= 1100 px`; wraps cleanly below. `Needs you · N` carries amber cue (`warn`) when `N > 0` without shifting layout. `All` and `Working` stay neutral. | Chips filter visible lanes (`needs-you`, `all`, `working`). `Group` switches `Attention` vs `Machine` (persisted in `keel.workers.group`). `Machine` includes all declared hosts plus observed/unavailable hosts. `Harness` lists observed harnesses. Visible labels on all selects. `?` opens shortcuts dialog. |
| List header & summary | `workers`, `laneSummary`, `needsYouQueue`, `control`, `connected` | Shows `Live workers`, lane summary counts, source-qualified freshness time when available (`observed_utc` UTC, never fabricated), and compact `Start a worker` trigger when interactive and not stopped. | `"N more in Decisions"` links to `#/decisions` using factory-scoped (not view-filtered) decision match count. Never displays `"0 need you"` without flagging incomplete host coverage. |
| Stale / coverage / stop banner | `workers.stale`, `workers.hosts_unavailable`, `connected`, `decisionsStale`, `control`, `governor.stopped` (admission-state change) | Red (`bad`) for local emergency stop (`paused`, `block_new`, `governor.stopped`). Amber (`warn`) for `revoke_l3`, `workers.stale`, `decisionsStale`, SSE `Snapshot (disconnected)`, and `hosts_unavailable` partial coverage. | Rendered whenever **any** condition is active, including non-empty rosters and filtered views (`Working`, `Needs you`). Names affected hosts and exposes `Refresh`. Never claims remote processes stopped from a local stop flag. |
| Attention lanes | `attentionLanes()` over scoped workers + `hosts_unavailable` | Four ordered lanes: `Needs you`, `Needs a look`, `Working`, `Idle & done`. Flat headers with lane title and count; no row motion on reorder. | `Needs you` sorted by priority (`p0`..`p3`), oldest `asked_utc`, then `workerKey`. `Needs a look` sorted `Blocked`/`Failed` → unscanned machine → `Unknown` → `Recovering`. `Working` and `Idle & done` sorted by youngest `elapsed`, then `workerKey`. `Idle & done` collapses when `> 3` items. |
| Machine groups | `machinesByUrgency(lanes)`, `shell.hosts_meta`, `status.hosts`, `network.hosts` | Ordered by most urgent row (never alphabetically). Header shows host OS mark, name, honest `HostConnectionCue`, coverage status (`Unreachable`, `Offline`, `Stale`, or `Scan incomplete`), worker count, and amber `Needs you · N` when `N > 0`. | Toggle expands/collapses group (`aria-expanded`). Reduced motion skips closing transition. |
| Worker row | `workers.workers[]`, `needsYouQueue().items`, `loops`, `leases`, `watching`, `controlled` | Shape-coded `StateGlyph` + visible state word (`Needs you` amber diamond; `Working` accent arc; `Starting` info dashed ring; `Waiting` / `Idle` / `Stopped` / `Stopping` muted; `Recovering` amber dashed ring; `Unknown` / `Blocked` / `Failed` red `square-bad`; `You're in control` amber diamond). Never green for running or waiting. | Click, `Enter`, or `Space` opens `WorkerDetail` (does not pin). Row shows summary, non-echo activity context, harness brand mark, project, branch/worktree, host + cue, observed time/age, optional glass link, and decision question preview (`↳ <title>` or fail-closed fallback). `Hand back` button names the worker and host. |
| Scan-incomplete row | `workers.hosts_unavailable`, `status.hosts`, `shell.hosts_meta` | Red `square-bad` glyph + host name + specific reason (`Offline`, `Unreachable`, `Stale`, or `Scan incomplete`) + honest connection cue (never `"SSH polling"` for an offline host). | Remains visible in `All` and surfaced via coverage banner under every filter chip. Clicking host offers `Machines` or `Refresh` inspection. |
| Empty, loading, error & Day-0 states | `workers`, `workersChecking`, `shell.meta.config_loaded`, `jobs`, `control` | Distinct states defined in [Empty, loading, error and Day-0 states](#empty-loading-error-and-day-0-states). | Never blanks the sheet body. Offers `Retry`, `Clear filters`, or `Create fleet config` / `Start a worker` as appropriate. |
| `WorkerDetail` & shared `WorkerPane` | `detail`, `workers/activity`, `openDecision()`, `paneControls`, `auth/session` | Side-by-side at `>= 1100 px`; full-width with `‹ Workers` below `1100 px`. Hides `WorkerDock` on Workers while open. Shows exited/stale banner if `detail` disappears from a fresh roster. | Same `WorkerPane` as `WorkerDock`. Header shows status badge, summary, harness, host, project/branch (PID stays under `Details`). Includes `Pinned · n` switcher, `Pin`/`Pinned` toggle, and `Close`. |
| Inline `DecisionCard` | `openDecision()` from `needsYouQueue().items`, `decisionContract.ts`, `decisionsStale` | Priority pill (`Urgent` red `p0`, `Soon` amber `p1`/`p2`, `Can wait` neutral `p3`). Shows `DecisionsStaleNotice` and pauses all actions while `decisionsStale` is true. Partial evidence (`evidence.complete === false`) offers zero invented options. | Keyboard `A–F` selects options, `Enter` sends reply or opens review plan, `L` folds locally (`Still in the queue`), `Details` opens drawer. Reply options and free text require `capabilities.nudge`. Answering never removes the item from the queue until backend resolution. |
| Control bar & `NudgeReceipt` | `controlled`, `leases`, `auth/session`, `useNudgeSender` | Neutral `Agent driving` vs amber `You're in control`. Receipt announces `Sending…` (after 1.5 s), `Sent · confirming on next check`, `Delivered` (green check only on explicit ack), `Not delivered · Retry` (red), or `Outcome unknown · Check again` (amber). | `Nudge` hidden unless `canNudge(session, worker)`. `Take control` disabled in read-only mode (does not pin before failing). `Hand back` follows action-tier guards below. |
| `Activity` / `Diffs` / `Terminal` tabs | `GET /api/workers/activity?host=&pid=`, `WS /api/workers/{id}/terminal` | Folded event runs (`› N events · Worked for <dur> · error`), filters (`All`, `Conversation`, `Tools`), monospace diff view with redacted lines, Watch-First terminal (`write_enabled: false` until live write transport exists). | `activity` errors show human explanation + `Retry`. `TerminalSurface` includes accessible region, live status region, and `Reconnect` button. |
| `Details` & `CliAttach` | `worker.*`, `lease`, `attachPreview()` | Both disclosures (`Details` and `Continue in your terminal`) start collapsed. Identifies whether command is backend-supplied or generated convenience command. | Copy button with clipboard fallback (`Select and copy`). Never claims exact PID attach for generated commands. |
| `StartWorker` drawer | `GET /api/projects`, `POST /api/actions/plan` (`job.dispatch`), `control`, `shell.meta.config_loaded` | Disabled/blocked with reason under emergency stop or Day-0 (`config_loaded === false`). Explicitly labels target host as local hub when remote `Machine` filter is active. | Tier 3 `confirm` action. Never auto-confirms on click. |
| `Milestones` (`StagePipeline`) | `GET /api/loops` filtered by `inFactory` | Collapsed `⋯` disclosure in Workers header when non-empty; omitted when empty. Stage highlights `Brief` → `Your merge`. | Opens milestone/stage inspector drawer on click. |
| `WorkerShortcuts` dialog | Static shortcut reference | Accessible modal dialog returning focus to trigger on close. | Copy matches actual keyboard scope (see OQ-6). |
| `Pinned · n` & `WorkerDock` | `pinned` (`MAX_PINNED_WORKERS = 4`), `watching`, `leases`, `pendingNudges` | Shows `Watching N agents` tray on non-Workers views; never renders two panes for the same worker. Uses host-qualified IDs in pop-out URLs. | Switching chip selects worker in `WorkerDetail`. Protected pins (active lease or busy) cannot be evicted or unpinned. |

### Amber needs-input rule and Overview v1 (K03) parity

1. **Tone contract:** Workers needing the captain's input (`lifecycle === "needs_captain"` OR matched actionable decision) stay **amber (`"warn"`)** with the diamond glyph and `"Needs you"` label everywhere on Workers: row glyph and label, `WorkerDetail` `StateBadge`, `MachineGroup` `Needs you · N` count, and `Needs you · N` filter chip cue.
2. **Red (`"bad"`) reservation:** Red is reserved for hard failures (`Blocked`, `Failed`, fail-closed `Unknown` probe, `Scan incomplete` / `Offline` / `Unreachable`), urgent `p0` decision priority pills, and emergency stops (`paused`, `block_new`, `governor.stopped`).
3. **Green (`"good"`) reservation:** Green is never used for `working`, `starting`, `waiting`, `idle`, or `needs_captain` workers. Green is reserved for healthy/succeeded/delivered receipts.
4. **Single identity matcher (K03 parity):** Extract one shared matcher used by `needsYouQueue()`, `attentionLanes()` (`decisionFor()`), and `WorkerPane` (`openDecision()`). It must match in order:
   - `worker_ref` matching host plus full `workerKey` (`host:pid` or `id`), or matching host plus bare `String(worker.pid)` (closing G-01b);
   - `item.id === "worker:" + key`, `item.worker_id === key`, `item.worker_key === key`, `action_params.worker_id === key`, or `action_params.worker_key === key`;
   - `action_params.host` (or `item.host`) equal to `worker.host` and numeric `pid` equal to `worker.pid`;
   - milestone loop match (`loop:<id>` or `item.milestone === id`) using both branch/loop records and `c.leases?.[key]?.milestone` (closing G-01d).
5. **No double counting:** Each unique `workerKey` with `lifecycle === "needs_captain"` contributes at most once to `needsYouQueue().count`. If a matching actionable decision exists, the decision represents that worker (no second item added). Unrelated decisions remain separate.
6. **Shared factory predicate:** Use one factory-matching predicate across `Workers`, `Overview`, and `Decisions` (closing G-01c).
7. **Honest `"N more in Decisions"` link:** Compute `matched` over the full factory-scoped roster and decision queue, not the currently filtered `lanes` subset (closing G-01e).
8. **Reconciling `waiting` (tool/model I/O):** Workers currently treats `waiting` as neutral (`""`) inside the `Working` lane, while Overview v1 treats `waitingWorkers > 0` as amber (`warn`). This mismatch is tracked in OQ-1 for captain decision before implementation.

### Canonical worker lifecycle mapping

| Wire value (`lifecycle` / `state`) | UI label | `StateGlyph` | Tone | Attention lane | Current baseline note |
| --- | --- | --- | --- | --- | --- |
| `starting` | `Starting` | `dashed-ring` | `info` | `Working` | Emitted only on `task_started` within `elapsed_s <= 15`. |
| `working` | `Working` | `arc` (spins unless reduced motion) | `info` (accent) | `Working` | Active CPU `> 0.5%` or `R` process state. Never green. |
| `waiting` | `Waiting` | `dashed-ring` | `muted` | `Working` | Tool/model/external I/O. Distinct from `needs_captain` (neutral per OQ-1). |
| `needs_captain` | `Needs you` | `diamond` | `warn` (amber) | `Needs you` | Explicit `human_driving`/`approval_wait` status event or matched open decision. |
| `recovering` | `Recovering` | `dashed-ring` | `warn` (amber) | `Needs a look` | Takeover, handback, or restart transition. |
| `stopping` | `Stopping` | `dashed-ring` | `muted` | `Idle & done` | Draining or `T`/`Z` process status (when probed by PID). |
| `stopped` | `Stopped` | `square` | `muted` | `Idle & done` | Reaped/exited (`X`). Roster drops `Z`/`X` (`workers_probe.py:205`). |
| `unknown` | `Unknown` | `square-bad` | `bad` (red) | `Needs a look` | Fail-closed when `probe_complete === false`, harness is `other`, or value is unrecognized. Add diagnostic reason (G-05e). |
| `state` includes `blocked` | `Blocked` | `square-bad` | `bad` (red) | `Needs a look` | Legacy/status override; no separate `LifecycleState` variant. |
| `state` matches `/fail/i` (or future `failed`) | `Failed` | `square-bad` | `bad` (red) | `Needs a look` | Backend `workers.rs` emits only `working` / `idle`; add `failed` only with backend producer contract (G-05a). |
| Controlled (`leases` / `Human Driving`) | `You're in control` | `diamond` | `warn` (amber) | `Needs you` or `Working` | Operator holds CLI lease. If open decision exists, `Needs you` label takes precedence in status word while control pill shows `You're in control`. |
| Exited / detached finished (`jobs`) | Job status word | `Pill` (`runTone`) | `good`/`bad`/`warn` | `Recent runs` | Shown in `EmptyRoster` today; add optional collapsed disclosure or view link when roster is non-empty (G-05b). |

### Action routing, Spec 39 tiers and guards

| Action | Spec 39 tier | Route / backend | Preconditions and guards | Confirmation and receipt |
| --- | --- | --- | --- | --- |
| Refresh roster / activity | `immediate` | `GET /api/workers?refresh=1`, `GET /api/workers/activity?host=&pid=` | Available in read-only mode. Single-flight / bounded retry for activity contention. | Inline update; preserves previous rows as `stale` on failure. |
| Inspect decision / job / milestone / host | `immediate` | Client drawer / navigation | Read-only. | Opens drawer or switches view; `"Open workers on this host"` preserves host filter. |
| Copy CLI attach command | `immediate` | Clipboard API (with select fallback) | Read-only; discloses `backend` vs `generated` source. | Status text `Copied` / `Select and copy`. |
| Open external glass link (`Rex` / `Omnigent` / `Herdr`) | `immediate` | Safe `http(s)` `<a rel="noopener noreferrer">` | Backend scrubbed URL; rejects credentials, control chars, secret markers. | External tab; no mutation. |
| `Nudge` / inline reply / free text | `confirm` (direct send, idempotent) | `POST /api/workers/{id}/nudge` | Requires `local_interactive` AND `capabilities.nudge` (or `nudge_hosts`). Blocked while `decisionsStale` or worker exited. Kept hidden behind `capabilities.nudge` with fail-closed `501 Not Implemented` backend in v1 (OQ-3). | Honest `DeliveryReceipt` (`Sending…`, `Sent · confirming on next check`, `Delivered`, `Not delivered · Retry`, `Outcome unknown · Check again`). Never fakes `Delivered`. |
| `Take control` | `confirm` | `POST /api/workers/{id}/takeover` (align with Spec 39 `tier`/`confirm_label`) | Requires `local_interactive`. Disabled if worker exited or emergency stop blocks new control. Loop-leased workers require explicit valid Task ID. Blocked on remote loop-leased workers in v1 until remote lease propagation exists (OQ-5). **Currently hub-local ledger only, hardcoded `Herdr`, `write_enabled: false`.** | Explicit `Take control?` modal with `Cancel` and `Take control`. Discloses CLI-only attach and hub-local scope for remote ad-hoc workers; blocks remote loop-leased takeover with explanatory message. |
| `Hand back` | `preview` (ad-hoc) / `confirm` (loop-leased) (OQ-2) | `POST /api/workers/{id}/handback` | Requires `local_interactive`. Disabled when busy or read-only. | 1-click immediate POST for ad-hoc workers; Spec 39 Tier 2/3 confirmation modal for loop-leased workers (OQ-2). Handles missing-lease `404` with `Clear saved control`. |
| `Start a worker` | `confirm` | `POST /api/actions/plan` → `POST /api/actions/confirm` (`job.dispatch`) | Requires `local_interactive`, `config_loaded === true`, and no active emergency stop (`paused`, `block_new`, `governor.stopped`). Compact trigger in non-empty Workers header, **hub-local only in v1 (explicitly labelled, OQ-4)**. | Tier 3 review sheet (`Start Codex` / `Start Claude`, `Cancel`). Never auto-confirms. |
| Decision action option | Per action's Spec 39 `tier` | `c.plan(action_id, action_params)` | Blocked while `decisionsStale` or `evidence.complete === false`. | Opens standard Spec 39 preview/confirm sheet. |

### Freshness, staleness, disconnection and emergency-stop rules

1. **Retained stale roster (`workers.stale`):** When a roster refresh fails after a previous successful scan, keep the previous rows visible for continuity, mark `workers.stale = true`, show a persistent amber banner (`"Stale readings — latest worker scan failed"` + `Refresh`), and disable claims of live resolution.
2. **Stale decisions (`decisionsStale`):** Keep `DecisionsStaleNotice` mounted in `WorkerDetail` and `WorkerDock`, and pause every decision action, option send, and free-text submit until a refresh succeeds.
3. **Disconnected stream (`c.connected === false`):** Show a `"Snapshot (disconnected)"` status cue inside Workers (matching TopBar / Overview v1) so cached rows are never mistaken for live updates.
4. **Source-qualified timestamps:** When backend responses include `observed_utc` (pending the worker-freshness change), display source-qualified UTC time (for example `workers 15:04 UTC`). On the baseline without `observed_utc`, show `"age unknown"` or `"cached"` rather than inventing a client clock timestamp or reusing `decisions.generated_utc`.
5. **Emergency stop precedence:** When `control.paused`, `control.block_new`, `control.pause_dispatch`, or `governor.stopped` (admission-state change) is active:
   - Display a red stop notice in Workers naming the reason and `keel stop --clear`.
   - Block `Start a worker` planning (`job.dispatch`) in both UI and backend (`actions.rs`).
   - Do not show `"Start one..."` in `EmptyRoster`.
   - Scope wording to the hub (`"New dispatch held on hub"`); never badge remote running workers as stopped from a hub-local control flag.
6. **`revoke_l3` without stop:** Display amber restricted notice (`"Autonomous actions revoked"`), not a red dispatch stop.

### Empty, loading, error and Day-0 states

| State | Condition | Required display |
| --- | --- | --- |
| Initial load | `!scanned && workersChecking` | Visible loading status inside the sheet body (`"Scanning hosts…"`), `role="status"`. Never blank. |
| Total scan failure | `!scanned && !workersChecking` | `role="alert"` card inside sheet body: `"Worker scan unavailable"`, `Refresh` button, and CLI fallback disclosure (`keel workers --json`). Never shows `EmptyRoster`. |
| Day-0 (no config) | `scanned && config_loaded === false && total === 0 && unavailable === 0` | Honest Day-0 state pointing to `Create fleet config` (Overview/Setup Hub) before `Start a worker`, plus interactive CLI hint (`codex` / `claude`). |
| True zero workers | `scanned && config_loaded !== false && all.length === 0 && unavailable === 0 && !stale` | `EmptyRoster` with stop-aware copy (`Start a worker` when open, stop notice when stopped) and real `Recent runs` (`jobs`). |
| Filtered to zero | `rowCount === 0 && (all.length > 0 || scoped.length > 0)` | `"No workers match these filters"` + `Clear filters` button. If `unavailableHosts.length > 0`, retain the partial-coverage banner above it. |
| Host filtered & unavailable | `scope` in `unavailableHosts` and `rowCount === 0` | Explicitly state `"<host> could not be scanned (unreachable / offline)"` + `Refresh` + `Show all machines`. **Never** display `"No workers on <host> right now."`. |
| Exited open detail | `detail` not present in fresh `workers.workers` (and `!workers.stale`) | Banner in `WorkerDetail`: `"This worker is no longer in the active roster."` Disable `Take control` and `Nudge`; keep `Close` and `Unpin` / `Clear saved control` available. |

### Multi-machine behaviour (day-one v1 cut)

Multi-machine support is mandatory in the January v1 cut.

1. **Host-qualified identity:** Every key (`workerKey`), DOM attribute (`data-worker-key`), CLI lease record, pin, selection, decision match, and demo pop-out dock URL (`#dock/host:pid` instead of bare `#dock/pid`) must qualify equal PIDs by host (closing G-09b). Add process start time or instance token to lease checks when the backend exposes it (G-09c).
2. **Complete declared host list:** The `Machine` filter dropdown must include every host declared in `shell.hosts_meta`, plus any host appearing in `workers.workers` or `workers.hosts_unavailable` (closing G-03c).
3. **Persistent partial-coverage honesty:** Whenever `hosts_unavailable.length > 0` (or a declared host is offline in `/api/status` or missing from the worker response), the coverage banner and summary must disclose the incomplete denominator regardless of active filter chip (`Needs you`, `Working`, `All`) or `Harness` filter (closing G-03a, G-03b).
4. **Distinguish failure modes:** Where backend evidence distinguishes states, display specific labels instead of generic `"scan incomplete"`:
   - `Offline` — host probe error / unreachable in `/api/status` (or `tailscale_health.online === false`).
   - `Unreachable` — SSH / worker probe failed (`hosts_unavailable`).
   - `Stale` — last successful roster retained after refresh failure.
   - `Scan incomplete` — probe returned partial output or deadline hit.
   `HostConnectionCue` must suppress `"SSH polling"` when the host is known offline, replacing it with `Offline` or `Unreachable` (closing G-03d).
5. **Cross-page host jump parity:** `openHost` (`"Open workers on this host"`), Floor (`showWorkersOn`), and Overview host cards must all navigate to `#/workers` with that machine filter selected and filters reset (closing G-09a).
6. **Remote action scope clarity:** Clearly label `Start a worker` as hub-local when a remote host filter is active (G-04c). Clearly disclose when `Take control` records a hub-local lease without pausing a remote loop (G-06c, OQ-5).
7. **Mixed-state aggregation:** Healthy workers on `node-b` stay visible and inspectable while `node-c` is unreachable or `hub` has an active emergency stop.

### Notifications v1 interface boundary

Generic Notifications v1 is a parallel lane and is not designed here. To stay
decoupled, Notifications v1 consumes only these read-only Workers contracts:

- **Entity key:** Canonical host-qualified `workerKey` (`id ?? "${host}:${pid}"`).
- **Event classes:** `worker-needs-input` (transition into `lifecycle === "needs_captain"` or newly matched actionable decision from `needsYouQueue()`), `guard` (transition into `blocked` / `unknown` / emergency stop / `hosts_unavailable`), and `done` (detached job completion or worker transition to `stopped` / `done`).
- **Deduplication:** Same `workerKey` + `decision.id` (when matched) as Overview v1 K03, so a worker asking a question with a matching decision fires one notification, not two.
- **Deep link:** `#/workers` with optional selected `host` and `workerKey` parameter so clicking a notification opens the exact row and `WorkerDetail` pane.

### Accessibility requirements

1. **Valid table / grid roles:** Either use `role="grid"` with valid gridcell/row semantics for selectable `<tr>` rows or replace `aria-selected` on `<tr>` inside `<table className="worker-table">` with `aria-current="true"` on the row's primary interactive control (closing G-08a).
2. **Unique accessible names:** Row `Hand back` buttons must include worker summary and host (for example `"Hand back <summary> on <host>"`). `Unpin` buttons must include host and PID or summary (`"Unpin <summary> on <host>"`). `Machine` and `Harness` selects must have explicit `<label>` elements (closing G-08c).
3. **Keyboard navigation and focus:** Preserve `j`/`k`/`ArrowDown`/`ArrowUp`, `n`/`N`, `Enter`, `g m`/`g a`, `/`, `?`, and detail keys (`A–F`, `Enter`, `L`, `R`, `T`, `Esc`). Never intercept shortcuts while typing in inputs, textareas, menus, dialogs, or terminals. On narrow viewports (`< 1100 px`), closing `WorkerDetail` via `‹ Workers` or `Esc` must return focus to the currently active worker's row even after switching pinned chips (closing G-08b).
4. **Reduced motion:** Under `prefers-reduced-motion: reduce`, freeze spinning working arcs, skip 180 ms group collapse transitions, and skip state-glyph crossfades.
5. **Contrast and non-colour cues:** Every state uses a unique `StateGlyph` shape plus a visible text word. Maintain `>= 4.5:1` contrast for text and `>= 3:1` for glyphs, focus outlines, and host marks in **both** dark and light themes, explicitly including amber `.warn` labels on group-tinted/selected rows and `.scan-row` entries (closing G-08e).
6. **Live regions:** Loading/summary lines, stale/coverage banners, `NudgeReceipt`, and `TerminalSurface` connection status use `role="status"` (`aria-live="polite"`); hard action/scan errors use `role="alert"`. `TerminalSurface` exposes `role="region"`, `aria-label`, and `type="button"` on `Reconnect` (closing G-08d).

## Acceptance criteria

- **AC-01 (K03 parity):** Given any mix of workers (local or remote), decisionless `needs_captain` workers, matching decisions (including bare-PID `worker_ref`), and unrelated decisions, Overview v1 `needsYouQueue().count`, Workers `Needs you`, and Decisions agree with zero double counting.
- **AC-02 (Factory parity):** Selecting a factory produces the same scoped worker/decision match set in Overview, Workers, and Decisions (`inFactory` and `scopedWorkers` unified).
- **AC-03 (Lease milestone parity):** A worker matched to a loop decision solely via its active CLI lease milestone is counted in `needsYouQueue()`, shown in Workers `Needs you`, and opens that decision in `WorkerDetail`.
- **AC-04 (`elsewhere` accuracy):** Filtering Workers to `Working`, one machine, or one harness never increases `"N more in Decisions"`.
- **AC-05 (Amber needs-input rule):** Every `Needs you` indicator on Workers (row glyph, row status word, `WorkerDetail` badge, `MachineGroup` needs-you count, filter chip cue) uses amber (`warn`) and a diamond glyph; zero `Needs you` indicators use red or green.
- **AC-06 (Red and green reservation):** `Blocked`, `Failed`, `Unknown`, `Scan incomplete`, urgent `p0` pills, and emergency stops use red (`bad`). Running, starting, waiting, idle, and stopped workers never use green (`good`).
- **AC-07 (Stale roster honesty):** When `/api/workers` refresh fails after a prior scan, existing rows stay visible, `workers.stale` is `true`, an amber stale banner with `Refresh` appears even when `rowCount > 0`, and no live resolution is inferred.
- **AC-08 (Disconnected honesty):** When `c.connected === false`, Workers renders a visible `Snapshot (disconnected)` notice.
- **AC-09 (No fabricated timestamps):** Without backend `observed_utc`, Workers does not display a synthetic timestamp or reuse `decisions.generated_utc` as worker freshness.
- **AC-10 (Partial coverage under filters):** When any host is in `hosts_unavailable` or missing from the scan, Workers surfaces partial coverage with the affected host name under `All`, `Working`, and `Needs you` filters, and never prints `"No workers on <host> right now."` for an unavailable host.
- **AC-11 (Declared host list):** Every host in `shell.hosts_meta` appears in the `Machine` filter dropdown even if offline or unmeasured.
- **AC-12 (Offline cue honesty):** An offline remote host does not display `"SSH polling"` beside its name.
- **AC-13 (Emergency stop guard):** Under `paused`, `block_new`, `pause_dispatch`, or `governor.stopped`, Workers shows a red stop banner with `keel stop --clear`, suppresses `"Start one..."` in `EmptyRoster`, refuses `job.dispatch` planning, and does not label remote running workers stopped.
- **AC-14 (Read-only & exited guards):** In read-only mode, `Take control` and `Hand back` do not pin or fire failing POSTs. When an open `WorkerDetail` target disappears from a fresh roster, an exited banner appears and control actions disable.
- **AC-15 (Honest nudge & Spec 39):** `Nudge`, reply options, and free-text answers stay hidden unless `capabilities.nudge` (or `nudge_hosts`) is advertised; when wired, unacknowledged sends never say `Delivered`. `Start a worker` uses `job.dispatch` preview → confirm and never auto-confirms.
- **AC-16 (Equal-PID multi-machine isolation):** Two workers sharing PID `42` on `workstation-a` and `node-b` maintain distinct rows, selection, pins, pop-out URLs, decisions, leases, and activity feeds.
- **AC-17 (Host jump parity):** `"Open workers on this host"` from `openHost`, `"Show workers on <id>"` from Floor, and Overview host links all filter Workers to the target host and reset hiding filters.
- **AC-18 (Empty/loading/error/Day-0):** Initial load, total scan failure, Day-0 no-config, true zero workers, and filtered-to-zero each render their distinct required state with non-blank body and actionable recovery.
- **AC-19 (Accessibility):** Zero invalid `aria-selected` on plain `<table>`, visible labels on selects, unique accessible names on row/dock buttons, deterministic focus restoration after switching pinned chips on `< 1100 px`, frozen motion under `prefers-reduced-motion: reduce`, and accessible `TerminalSurface` regions.
- **AC-20 (Contrast):** Text passes `>= 4.5:1` and glyphs/marks pass `>= 3:1` in dark and light themes, including amber `.warn` text and `.scan-row` on group-tinted and selected rows.

## Single-machine test plan

Run with one local host (`workstation-a` / `local`). Total: **14 test cases**.

| ID | Layer | Setup | Steps | Expected result |
| --- | --- | --- | --- | --- |
| SM-W01 | Unit/Component | Healthy local roster with `starting`, `working`, `waiting`, `needs_captain`, `recovering`, `stopping`, `stopped`, `unknown` workers. | Render `WorkersView`; inspect lanes, glyphs, status words, and tones. | Exact lane placement and labels per lifecycle table; `needs_captain` is amber diamond; `working` is accent arc (never green); `unknown` is red `square-bad`. |
| SM-W02 | Unit/Component | Decisionless `needs_captain` worker; matching decision (including bare-PID `worker_ref`); unrelated decision; lease-only loop decision. | Evaluate `needsYouQueue()`, `WorkersView`, `WorkerDetail`, and `DecisionsView`. | Counts match across all surfaces (no double counting); `WorkerDetail` opens the matched decision card; `"N more in Decisions"` stays exact when filtered to `Working`. |
| SM-W03 | Unit/Component | Non-empty roster; simulate `/api/workers` refresh failure (`workers.stale: true`) and SSE disconnect (`connected: false`). | Rerender `WorkersView` and `WorkerDetail`. | Rows stay visible; amber stale banner and `Snapshot (disconnected)` notice render; no fabricated timestamp; `DecisionsStaleNotice` pauses decision actions. |
| SM-W04 | Unit/Component | Factory filter configured with repo path matching `worktree`/`branch` only. | Select factory in top bar; inspect Overview, Workers, and Decisions. | All three views agree on scoped workers and decisions with zero mismatch. |
| SM-W05 | Unit/Component | Active emergency stop (`paused`, `block_new`, `pause_dispatch`, or `governor.stopped`), then `revoke_l3` only, then cleared. | Render `EmptyRoster` and non-empty `WorkersView`. | Stop shows red banner + `keel stop --clear` and suppresses `"Start one..."`; `revoke_l3` shows amber restricted warning; clear restores normal view. |
| SM-W06 | Unit/Component | Empty roster (`config_loaded: true`), Day-0 (`config_loaded: false`), initial load (`workersChecking: true`), total scan failure (`workers: null`), filtered-to-zero. | Render each state in `WorkersView`. | Each state renders its distinct required UI and recovery action; sheet body is never blank. |
| SM-W07 | Unit/Component | Read-only session (`interactive: false`) and open `WorkerDetail` whose worker disappears from next fresh roster. | Inspect `Take control`, `Hand back`, and `Nudge` states. | Read-only controls do not pin or fire failing POSTs; exited detail shows exited banner and disables `Take control`/`Nudge`. |
| SM-W08 | Browser/E2E | Desktop `1440×900` and narrow `390×844` / `900×800` in dark and light themes; 12+ workers incl. `needs_captain`, `working`, and `unknown`. | Navigate with `j`/`k`/`n`/`N`/`Enter`/`g m`/`g a`/`/`/`?`/`Esc`; switch pinned chip on narrow viewport and click `‹ Workers`; inspect contrast and reduced motion. | Valid table/grid ARIA; unique button names; visible select labels; focus returns to active row; zero looping animations under reduced motion; text `>= 4.5:1`, glyphs `>= 3:1` on tinted/selected amber rows. |
| SM-W09 | Browser/E2E | Interactive session with `capabilities.nudge: true`; worker with structured decision card; `Start a worker` drawer. | Select option via `A–F`, type `"abc"` in answer field, send reply; open `Start a worker` and click `Review plan`. | Typing never changes radio choice; receipt shows `Sent · confirming on next check` (never `Delivered` without ack); `job.dispatch` plans without auto-confirming. |
| SM-W10 | Browser/E2E | Concurrent `WorkerDetail` + `WorkerDock` mount with `/api/workers/activity` returning `503` then `200`. | Click `Retry` in `Activity` tab; open `Terminal` tab. | Shows clean error + `Retry`, recovers to events; `TerminalSurface` exposes accessible region, live status, and Watch-First locked input. |
| SM-W11 | API/CLI | `keel/tests/v4_workers.rs` and `keel/tests/spec25_workers_glass_deploy.rs` offline fixtures. | Run `keel workers --json`, `GET /api/workers`, `POST /api/workers`, `GET /api/workers/activity`, `POST /api/workers/{id}/nudge`, and `job.dispatch` under stop. | Cap at 32 workers, secrets scrubbed, `POST /api/workers` returns `405`, `nudge` returns `501`, `job.dispatch` refuses under stop, `Z`/`X` drop behavior verified. |
| SM-W12 | Live | Authorised local test machine (`workstation-a`) with real coding agent process (`codex` or `claude`) and zero mocks. | Start worker; verify row, `Activity`, `Diffs`, `Details` (PID/RAM/CPU), and `Recent runs` after exit. | Real process appears with scrubbed metadata, valid `elapsed`, accurate lifecycle, and exits cleanly to disappeared-worker state. |
| SM-W13 | Live | Authorised local test machine with live `keel ui` on loopback; Day-0 empty config dir, then valid `fleet.yaml`. | Run `keel stop --pause --reason test`, attempt `Start a worker`, run `keel stop --clear`; perform ad-hoc `Take control` and `Hand back`. | Stop blocks dispatch in live UI/API; clear restores it; takeover creates real ledger receipt with `write_enabled: false` and `cli_only`; handback closes it; record receipts. |
| SM-W14 | Live | Authorised local test machine in both dark and light themes at desktop and narrow viewports. | Trigger a real failed refresh (stop/restart backend or block route briefly), reconnect, and check `Snapshot` → `Live` recovery. | Retained rows marked stale while failing; no false `All clear`; live state returns cleanly on reconnect. |

## Multi-machine test plan

Use generic host IDs: `workstation-a` (`hub`, local), `node-b` (`spoke`, SSH), and
`node-c` (`spoke`, SSH). Total: **12 test cases**.

| ID | Layer | Setup | Steps | Expected result |
| --- | --- | --- | --- | --- |
| MM-W01 | Unit/Component | Workers on `workstation-a` and `node-b` both with PID `4242`; one `needs_captain` on `node-b` with `worker_ref: { host: "node-b", worker_id: "4242" }`. | Render `WorkersView`, `WorkerDetail`, `Overview`, and `Decisions`. | Equal PIDs stay distinct; only `node-b:4242` gets the decision and amber `Needs you`; `workstation-a:4242` stays unaffected. |
| MM-W02 | Unit/Component | `node-c` in `hosts_unavailable`; `node-b` healthy with `working` worker; filter switches to `Needs you` and `Working`. | Inspect coverage banner, `laneSummary`, `ScanRow`, and `Machine` dropdown. | Coverage banner names `node-c` under **all** three chips (`All`, `Working`, `Needs you`); `node-c` never reported healthy or zero workers. |
| MM-W03 | Unit/Component | `Machine` filter set to `node-c` (unavailable); click `Working` and `Needs you`. | Inspect empty area and controls. | Displays `"node-c could not be scanned (unreachable / offline)"` + `Refresh` + `Show all machines`; **never** `"No workers on node-c right now."`. |
| MM-W04 | Unit/Component | `shell.hosts_meta` declares `workstation-a`, `node-b`, `node-c`; `node-c` is offline in `/api/status` and absent from `workers.workers` and `hosts_unavailable`. | Open `Machine` dropdown and group by `Machine`. | `node-c` appears in dropdown and shows honest unmeasured/offline state; `HostConnectionCue` does not say `"SSH polling"` when offline. |
| MM-W05 | Unit/Component | `workstation-a` (`hub`) has active emergency stop (`paused` / `governor.stopped`); `node-b` has active `working` workers. | Render `WorkersView`, `StartWorker`, and `MachineGroup` headers. | Stop banner shows hub-local stop + `keel stop --clear`; `Start a worker` blocked; `node-b` workers stay `Working` (never badged stopped). |
| MM-W06 | Unit/Component | `openHost` (`"Open workers on this host"`), Floor `showWorkersOn("node-b")`, and Overview host card click. | Invoke each jump while `Harness` or `Working` filter is active. | Every entry point opens `#/workers` filtered to `node-b` with hiding filters reset. |
| MM-W07 | Browser/E2E | Two-host fixture (`workstation-a`, `node-b`) with equal PIDs (`4242`), `node-b` pinned; open `#dock/...` pop-out URL. | Group by machine (`g m`), switch pinned chips, inspect pop-out URL and `Start a worker` while `node-b` is selected. | Machine groups ordered by urgency (`node-b` first if it has `Needs you`); pop-out URL is host-qualified (no PID collision); `Start a worker` explicitly notes hub-local dispatch target. |
| MM-W08 | Browser/E2E | Three-host fixture with `node-b` `needs_captain`, `node-c` unreachable/offline, dark and light themes at `1440×900` and `900×800`. | Verify contrast of `.scan-row`, `.machine-group-needs`, and remote `HostConnectionCue` on tinted rows. | Non-colour shapes distinguish `Needs you`, `Working`, and `Offline`/`Unreachable`; contrast passes `>= 4.5:1` text / `>= 3:1` glyphs in both themes. |
| MM-W09 | API/CLI | `keel/tests/v4_workers.rs` configured multi-host roster (`desk`, `peer`, `offline`) + `spec25_workers_glass_deploy.rs`. | Run `keel workers --config fleet.yaml --json`, `--host peer`, and `--host unknown`; verify `enrich_worker_glass` across local and remote hosts. | `hosts_probed: 3`, `hosts_unavailable: ["offline"]`, host-scoped filter returns only `peer`, unknown host fails cleanly, glass URLs scrubbed of secrets. |
| MM-W10 | Live | Authorised `hub` (`workstation-a`) + real SSH `spoke` (`node-b`), both running real agent processes (equal PID tested via fixture/secondary process if feasible). | Open Workers in live Studio; inspect both hosts' workers, remote `Activity`/`Diffs`, and glass handoff link (`Rex`/`Omnigent`). | Both hosts render with accurate host-qualified identities, live metadata, scrubbed diffs, and working safe external handoff links (no credentials leaked). |
| MM-W11 | Live | Authorised `hub` + real SSH `spoke` (`node-b`). | Block SSH / stop network to `node-b` while `node-b` workers are listed; trigger refresh under `All`, `Working`, and `Needs you`; restore connectivity and refresh. | `node-b` transitions honestly to `Unreachable`/`Offline` (and prior rows flagged stale); partial coverage stays visible under every filter; recovers cleanly after reconnect. Record API payloads and screenshots. |
| MM-W12 | Live | Authorised `hub` + real SSH `spoke` (`node-b`) with active remote worker. | Run `keel stop --pause --reason fleet-test` on `hub`, verify Workers UI and `Start a worker`, verify `node-b` worker continues running unbadged as stopped, then run `keel stop --clear`. Also test `Take control` on a remote worker and verify disclosed hub-local scope. | Local stop holds hub dispatch without claiming `node-b` stopped; remote takeover honestly discloses hub-local ledger scope; record receipts. |

## Definition of Done / Exit gate

Workers page v1 may be checked off **only when all three gates pass**:

1. **Approval gate:** Captain approves Spec 44 and sets ADR-0045 to `Accepted`.
   `python3 scripts/check_keel_records.py --before 44` passes before
   implementation begins.
2. **Automated dual-mode gate:** Both the single-machine (`SM-W01`..`SM-W11`)
   and multi-machine (`MM-W01`..`MM-W09`) automated matrices pass alongside:
   - `pnpm run typecheck`
   - `pnpm exec vitest run`
   - `pnpm run lint`
   - `pnpm run build` (compressed bundle budget `<= 650 KiB` brotli)
   - Playwright Workers specs (`workers-detail.spec.ts`,
     `workers-decision.spec.ts`, `overview-workers.spec.ts`, plus new v1
     coverage) in dark and light themes
   - `cargo test --locked --offline --test v4_workers --test spec25_workers_glass_deploy --test spec40_lifecycle_and_read --test ui_bundle`
   - `python3 scripts/check_keel_records.py`
3. **Mandatory separate live integration gate:** **Both** single-machine live
   cases (`SM-W12`..`SM-W14`) **and** multi-machine live cases
   (`MM-W10`..`MM-W12`) pass on real authorised test machines with recorded
   revision, platform, API payloads, receipts, and screenshots. Mocks and
   fixtures **cannot** satisfy this gate. Unrun checks or unavailable hosts
   remain explicit blockers, never passing cases.

## Out of scope

- Generic Notifications v1 design, delivery channels, throttling, and user
  preferences (parallel lane).
- Interactive browser PTY write streaming (`write_enabled: true`).
- Implementing the admission-state or worker-freshness backend changes inside the Workers UI slice.
- Redesigning Overview, Decisions, Floor, or the global rail layout beyond the
  parity fixes named in G-01, G-05c, and G-09a.
- Remote host `job.dispatch` orchestration or multi-host distributed stop
  propagation (unless separately approved by the captain).

## Resolved captain decisions (2026-12-21)

1. **OQ-1 — `waiting` (tool/model I/O) tone:** Reserve amber (`"warn"`) strictly for `needs_captain` / open decisions; keep pure `waiting` (tool/model I/O) neutral across Workers (and in parity with Overview v1).
2. **OQ-2 — `Hand back` confirmation tier:** Require Spec 39 Tier 2/3 confirmation for loop-leased workers; keep 1-click for ad-hoc workers.
3. **OQ-3 — Live `POST /api/workers/{id}/nudge`:** Keep `Nudge`, reply options, and free-text answers hidden behind `capabilities.nudge` (keeping fail-closed `501` backend) in v1.
4. **OQ-4 — `Start a worker` visibility and target host:** Add a compact `Start a worker` trigger to the non-empty Workers header, hub-local only in v1 (explicitly labelled).
5. **OQ-5 — Remote worker takeover semantics:** Block takeover on remote loop-leased workers in v1 until remote lease propagation exists (with a clear message explaining why).
6. **OQ-6 — Global `?` shortcuts dialog:** Keep `?` global across Studio and update its copy.
