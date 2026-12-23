# 15 · Host health and worker admission

Status — Implemented

The owner accepted the admission change under ADR-0016 on 2026-12-14.
The live experiment requires separate approval.

An owner should be able to leave a machine under load without another
batch of workers making it worse. The active session must remain usable.

```text
Host measurements → Governor → Eligible hosts → Existing router
                         ↓                           ↓
                  Reason and age             Selected or held
                                                     ↓
                                    Next attempt checks again
```

Keel decides per host. A fleet overview can summarise the worst reading.
It must not make every machine inherit one host's condition.

## Existing evidence

Use `keel watch --once --json` on the intended host to read memory, swap,
disk, sample time, pressure where available and the governor verdict.
Use `keel workers reap --dry-run --json` to preview the existing lease
policy separately. Pressure alone never proves that a worker is abandoned.
The governor's shorter idle recommendation does not change a lease.

The [router](../../src/router.rs) admits background work only on a
reachable Green host. A configured cap requires a known free slot.
Selection describes the current sample. The caller checks again on its
next attempt. The [factory tests](../../tests/v4_factories.rs) exercise
foreground and background routing across two hosts. The [milestone
tests](../../tests/v4_remote_loop_deploy.rs) check that a hold precedes
worktree creation and the assigned commands.

## First change for approval

1. Apply the governor's background rule in [routing](../../src/router.rs)
   before profile preference, host affinity or scoring. Use the same
   low-priority classification as the existing budget check. It covers
   p2, p3 and unprioritised batch or maintenance requests. The existing
   milestone runner sends p2. Keep foreground behaviour unchanged.
2. Red, unavailable and unrecognised host states cannot take work. Yellow
   cannot take new background work. A Green host with a configured worker
   cap must report a count below that cap for background work. A missing
   count cannot prove a spare slot. Keep each host rejection diagnosable.
3. Reuse the existing route result. If all hosts are held, return a block
   without starting a worker. Preserve stop, account, project, quota,
   host pinning and build budget checks. New capacity does not clear a stop.
   A later attempt recomputes the decision with fresh inputs.
4. Use the existing probes. No extra network or model call, service,
   per-prompt hook, file write, sleep or new scheduling loop. Add constant
   work per candidate and no unbounded history. Measure overhead with a
   fixed local fixture. Target under 1 ms for the complete pure decision
   across 32 hosts and 128 accounts and no retained state between calls.

## Acceptance

| Input | Expected effect |
| --- | --- |
| Preferred Yellow and eligible Green, p2 | Green wins. Show why Yellow was excluded. |
| Only Yellow, p3 or implicit maintenance or batch | Hold. No worker starts. |
| Only Yellow, explicit urgent foreground work | Preserve existing eligibility and all other checks. |
| Swap at warning limit, one byte above, then above critical | Respect configured comparisons. Green, Yellow, Red with other metrics healthy. |
| Red, unreachable or unknown host state | No selection even with a preferred account. |
| Green, configured cap, count absent or at cap | Hold background work. One known free slot restores eligibility. |
| Yellow then Green with a stop or exhausted budget | Remain blocked. A clean recheck may select once constraints clear. |
| Host changes after selection | Selection is advisory. Do not present it as a lease or a launch receipt. |

Test the pure decision and the real entry points offline. Check that a
denied milestone creates no worktree or subprocess for the assigned task.
Compare a valid foreground route with its prior behaviour. Verify a
standalone host and a mixed fleet. A passing router test cannot establish
that an external coordinator obeys it.

## Proposed launch adapter

This later step requires separate approval. A coding agent would ask Keel
once per dispatch attempt, including direct Omnigent launches and optional
Firstmate assignments. Apply this to each new child. No per-turn prompt,
polling loop or automatic retry.

1. **Bind the request.** Before selection, verify which host is local to
   the caller and which remote identities it can reach. Limit private
   profiles to the authorised project, provider and host. Hold on an
   ambiguous origin or scope. Record the owning lead, parent, task, attempt,
   repository, branch, full commit, allowed paths and actions. Require a
   capable host, requested model, provider quota and matching toolchain.
   Preserve lead ownership. Hold unsupported launch paths as unverified.
   Never silently substitute a destination or model.
2. **Check fit.** Check available memory, system pressure and paging trends
   on each host from fresh samples. Estimate peak additional memory for
   the worker, tools, builds and concurrent children. Subtract the host
   margin, unconsumed reservations and expected growth of active work
   from available memory. Exclude resident use already counted. Hold on
   missing estimates, stale samples, rising pressure or insufficient room.
   Keep running work intact.
3. **Reserve before launch.** Keep one pending assignment per case, revision
   and attempt. After permission, the destination atomically reserves
   slots and memory until a deadline. Count leads, orchestrators and
   workers on their actual host. Hold competing requests that cannot fit.
   Before launch recheck the claim, capacity, stop controls, permission,
   exact checkout and scope. Preserve edits.
   Release unused claims on cancellation or expiry. Reconcile an uncertain
   start by attempt ID before retrying. Never reclaim a running worker
   solely because its claim expired.
4. **Report what happened.** Keep the recommendation, pending permission,
   reservation, confirmed start and final result distinct. Require a
   launch receipt with the actual host, model, child ID, parent and
   revision. Match the final outcome and evidence to that attempt.
   Missing receipts leave execution or completion unknown. Measure probe,
   selection and reservation time separately from permission wait, launch,
   first useful reply and completion. Compare peak use with the estimate.

### Proposed offline adapter tests

| Fixture | Expected result |
| --- | --- |
| Local binding belongs to a different caller, or profile is outside scope | Hold before selection. Never borrow another profile. |
| Stop active or CI budget preempts p2 despite a preferred verification host | Stop takes precedence. Otherwise return `preempted_ci_budget` for the held p2 request. Select no host. A separate supervised check cannot clear the hold. |
| Green Linux worker and preferred Yellow desktop, eligible background build | Select Linux only if the build fits and its toolchain matches. If pinned to the desktop, hold. |
| Green with 6 GiB available, 2 GiB reserved, 1 GiB margin and a 4 GiB job, or missing pressure data or a stopped project | Block each case before launch. Spare provider quota cannot override a block. |
| Two leads race for the last slot or memory allowance | One claim succeeds. Cancellation frees an unused claim. A repeated attempt cannot start a duplicate. |
| Permission pending, host unreachable, model missing, changed revision or wider write scope | Start nothing. Explain the blocker and preserve active work. Recheck after any delay. |
| Launch acknowledged without a child receipt, or an earlier attempt replies | Keep the current result unknown. Verify actual placement and require a matching reply before recording completion. |

## Subsequent automation requires separate approval

- **Watch and explain.** Show the host, sample age, threshold, trend,
  available memory and operating system pressure. Distinguish high swap
  from active paging. Unknown readings stay unknown. Separate running
  work, waiting decisions, open sessions and occupied launch slots.
- **Recover gradually.** Require two distinct healthy samples in the
  configured freshness window. Allow one reserved start, then remeasure.
  Invalidate stale, repeated, out-of-order or different-boot samples.
  Test concurrent leads racing for the last slot, reconnect, cancellation,
  restart, sustained pressure and oscillation. Bound retries and surface
  the reason when no host can recover.
- **Remediate only by policy.** Preview eligible expired leases. Any
  future apply path must revalidate ownership, process generation,
  protections and scope immediately before an action. Preserve active
  sessions and unsaved work. Record before and after evidence, outcome
  and a stop switch. Never automatically clear swap, reboot a host,
  wipe state or terminate an unrelated process.

Measure time held, peak concurrency, time to first useful reply, completed
work, retries, worker losses and coordination overhead. Keep synthetic
verification separate from any approved live experiment.

## Reopened for the January v1 cut

The owner approved reopening this specification on 2026-12-20 for the January v1 cut: every status surface reports the effective admission state, including an emergency stop set by another process.
Implemented locally in Wave W2a.

### Wave W2a implementation evidence

Effective admission preserves resource evidence while reflecting external stop and
resume controls. Governor, advisor, MCP projection and warm Studio cache tests
cover this behavior. Live pressure experiments remain separately authorized.
