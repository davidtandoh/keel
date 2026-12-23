# 05 · Studio and delivery guarantees

Status — Implemented

The checks below define completion.

An operator should see which work stopped, inspect the evidence and open the
right tool without guessing whether an agent ran. A new adopter should be able
to use the same console with one laptop and no external services.

## What ships together

The private manifest supplies a control host and an optional Omnigent HTTPS
origin. Studio reads that origin from the shell snapshot. A user click opens a
separate tab without passing the referring URL or a window handle. Studio
does not probe the origin, invent a session ID, or proxy terminal input.
Omitting the origin removes the link. Public export drops the origin before
checking the resulting document.

A single instrument strip shows the governor and admission state together.
On narrow screens, Instruments reveals quota, traces and recommendations.
Tools reveals the factory selector, jobs, billing, search and preferences.
The decision queue stays visible. Open milestones link to Workers. Paused work
must never appear as a green success count.

## Interaction checks

| Workspace | Operator action | Evidence required |
| --- | --- | --- |
| Floor | Focus a host, toggle a layer and return to the fleet | Canvas and text alternative agree. At 390 × 844 the workspace starts above 270 px with the two-host fixture. |
| Flows | Inspect each trace boundary | Missing input identifies the affected source. An absent trace is never counted as a pass. |
| Matrix | Select a drift cell or network host | Show installed and expected values, sample age and an available next action. |
| Method | Open a skill and inspect the evidence | Distinguish invocation history, incomplete collection and measured model benefit. |
| Projects | Filter and open a project with the keyboard | Show the resolved catalog source and explain any private override. |
| Workers | Follow a paused milestone and pin a worker | Keep the selected factory. Show which stage stopped and why. Watch remains read-only. |

These are acceptance criteria. Existing tests cover only part of this table.
Add keyboard and pointer tests for each action. Check both themes, reduced
motion, no data, stale data and a heavily populated fleet. On small screens
keep scrolling local to large diagrams. Give focus back to the triggering
control after closing a drawer.

## Next runtime changes

1. Give dispatch and the milestone runner one admission decision before
   worker launch. The current change shares the low-priority continuous
   integration (CI) budget check. It leaves worker launch and reviewer
   selection separate. Test a blocked host, stale quota, an active stop and
   exhausted CI allowance against each caller. A denied job creates no worktree.
2. Separate admitted, leased, started and finished receipts. Correlate each
   with the immutable envelope digest and a stable attempt ID. Reject a
   digest mismatch before applying a stage. A dry run writes no receipts.
3. Write accepted review intent to the ledger before advancing a branch.
   Include the old and expected commit IDs, iteration and finding ID. Under
   the existing lease, advance only from the expected old commit. If the
   branch already points at the target, resume at the finding. Stop on any
   other commit. Deduplicate by finding ID, confirm completion durably, then
   expose the next phase. Keep old records readable.
4. Inject failure before and after each write. Include a full finding file,
   ledger byte limit, conflicting branch movement and process restart. A
   repaired retry must converge to one advance and one finding without
   invoking the reviewer again. Never truncate history automatically.

Keep the current file-backed reducer until these tests show a need for a
different store. Roll back the interface by restoring its matching embedded
bundle. Remove the optional URL from the manifest before using an older
strict parser. Ledger format changes require a separate migration review.

## Approved for the January v1 cut

The owner approved this specification on 2026-12-20 for the January v1
cut: worker roster freshness (`as_of`, `stale`, per-machine `last_seen`)
and typed per-host probe failure reasons surfaced in Studio. Implemented locally in Wave W2a.

### Worker observation contract

The [roster fields](../cli-reference.md#worker-roster-freshness) separate
observation time from coverage. Keep `hosts_unavailable` and add
`host_failures` and `partial`. Show each failure and the last successful
observation on Workers. Label incomplete scans in the Overview Workers cell.

If every probe fails, Studio may reuse the previous roster for the same
manifest. Mark that roster `stale` and keep its `as_of` and `last_seen`.
Use the latest failure reasons. A successful sample from any host replaces
the worker list and clears `stale`. Keep earlier `last_seen` times for
hosts that still fail. Exclude stale observations from lease lookup.

### Wave W2a implementation evidence

Worker scan timestamps, typed host failures and stale recovery are covered by
`tests/worker_freshness.rs`, worker unit tests and Studio store/view tests.
The broader interruption and restart matrix above remains separate acceptance work.
