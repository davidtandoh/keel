# 18 · Check fleet sync after a merge or update

Status — Implemented

ADR-0019 covers manual comparison only.
On 2026-12-13 the owner replied “Approve the read-only comparison”.
Only offline comparison of supplied evidence is in scope. Remote refresh,
automated reconciliation and all mutations remain proposed.

A merged change can reach a checkout while an agent still uses an older
binary or tool list. Show exactly which copy each session can use.

```text
Trusted target → host producer checks each layer → redacted local evidence → Keel
                        ↑
               manual request only
```

A notice is only a proposed future hint. It grants no access or authority.

## First slice · compare without changing state

Plan the explicit command
`keel fleet compare --target TARGET --evidence EXPORT [--as-of UTC] [--json]`.
The operator supplies two local regular files. Do not discover files or
query a remote. Keep the existing workspace-sync owner
and schedule unchanged. Never invoke the job, wrapper, pull helper or
installer for a comparison. Register no additional scheduler.

1. The operator selects a registered project, host, profile and scope.
   Resolve the canonical remote, approved aliases and exact full ref from
   trusted local configuration. Reject a changed or ambiguous origin. For a merge,
   use the destination branch after merge. For tracked updates, use the
   designated branch. For review, pin the expected repository, base and
   head refs and both full commit IDs. Keep review work separate from
   release targets. A moved pin requires a new handoff.
2. Use supplied producer observations. A future remote refresh would
   require separate authority to query the exact registered ref. Verify
   the returned ref and full commit SHA. Compare the expected and local
   commits, Git trees and scoped SHA-256 digests, including expected absence. Check staged,
   unstaged and untracked changes and active ownership. A cached zero lag
   proves nothing about the live tip. If objects are missing, report
   unknown ancestry or content. Do not fetch or switch the checkout.
3. Compare each row with independently selected target bindings for
   canonical origin, full ref or review pins, project, host, profile,
   component, file scope and client session. An observation cannot set
   the target. Reject missing or invalid targets without partial output.
   A changed binding makes the affected layer ambiguous. Require positive
   evidence of clean, inactive ownership and recorded verification before
   reporting a source match. Preserve dirty and active flags separately.
4. Report each layer separately. Record target, observation, time, scope
   and reason. Missing, stale, conflicting or unreachable evidence stays
   visible. A matching layer cannot clear a mismatch in another.
5. After a failed or uncertain apply, compare the actual installed
   version and digest in each selected scope with the approved artifact
   on the next check, even if the source SHA is unchanged. Report drift
   or unknown until verified. Never retry an install from this check.

### Dated comparison and replay

Always report live currency as unknown. This offline command can never
verify a current state or authorise a write. A future currency claim
would require independent freshness and ordering evidence. Use the local
clock or an explicitly labelled replay time for ages. Use the trusted
target issue time and maximum age. A future time is unknown. An expired
target or observation, or one predating the target, is stale. Keep the
recorded reason visible. Missing evidence stays unknown.

For each layer take the greatest observation timestamp, regardless of
input order. A newer failure supersedes an older success. Collapse
identical duplicates. Conflicting latest observations at the same time
are ambiguous. Never infer that a stopped instance has a replacement
or that a client rediscovered a restarted server.

| Layer | Required evidence |
| --- | --- |
| Source | Exact remote and local commits, content identity, dirty state and active owner |
| Installed | Owner-approved artifact digest and version versus the resolved copy for each user or system installation |
| Running | Loaded build identity and process generation from that instance. An executable on disk cannot prove a running version. |
| Client catalogue | That client's observed tool names and schema digest for its session and server generation. A server restart cannot prove rediscovery. |

Keep the detailed comparison local. Reuse the [Spec 09 export](09-fleet-freshness.md)
for checkout observations only. Keel reads on demand. [Spec 16](16-handoff-verification.md)
remains proposed. Do not overload Git state with install or runtime status.
Any new display fields require a reviewed contract. Allow only opaque
identifiers, revisions, digests, fixed states, timestamps and timings.
Exclude paths, remote URLs, private names, commands, credentials, prompts,
raw errors, catalogue contents and write tokens from exports and errors.

## Later policy · separate approval required

- **Recover missed changes.** A merge, tracked update or approved install
  change can mark a registered target pending. Never take a repository,
  ref, command or access grant from an event. Coalesce to one pending
  item per target. On explicit refresh or reconnect, reconcile all tracked
  targets against current authority, even without a notice. Recheck the
  live tip on delayed or duplicate events. Skip an already verified
  generation. Preserve the last observation with its age while offline.
  Hold on deletion, rewritten history or an unavailable check.
- **Prepare new sessions.** Under a separate staging grant, prepare a
  clean, versioned workspace for the exact commit. Verify content and
  recheck the target before atomically changing the new-session pointer
  only if its prior generation still matches. Keep active, dirty,
  divergent and unpublished copies intact. Never reset an existing tree.
- **Protect writes.** Direct agents and optional Firstmate workers use
  the same handoff. Before resume and each write batch, recheck the
  destination, live ref, checkout, scope and read baseline. Stop on drift.
  A preflight can race. Under an exclusive workspace lock, compare the
  original file digests again before replacing files. Require conditional
  publication against the observed tip. Reject competing
  updates, preserve the local commit and verify the remote after push.
- **Update installations separately.** Bind an owner grant to the host,
  profile, artifact digest and rollback target. Recheck before each action.
  Installation grants no restart or client refresh. Stop on partial
  results. Withdraw a failed candidate from new sessions and, only with
  authority, restore the last verified pointer or artifact. Recheck every
  layer. Never discard active work or retry an uncertain mutation blindly.

## Manual acceptance

Use synthetic CLI fixtures in `tests/fleet_compare.rs`. Verify unchanged
inputs and workspace, with no configured tools or credentials. Test
hostile fields, malformed data, missing files and links. Require fixed
errors on both text and JSON paths. Check stdout and stderr for private
markers, paths, input values and raw errors. Verify the existing Spec 09
checkout export and tests remain unchanged.

| Synthetic input | Required result |
| --- | --- |
| Independent target missing or supplied by observation | Reject. No fallback to the observed identity. |
| Swapped profile, changed origin or moved review pin | Reject a match even for identical bytes. |
| New offline failure then replay of old success, or conflicting latest duplicates | Keep failure or ambiguity visible. Live status stays unknown. |
| Clean with unknown ownership, stopped process or missing client discovery | No inactivity, replacement or client match inferred. |
| Clean B with cached zero lag, remote C, plus dirty, divergent and active peers | Report drift. Dry run changes nothing. Preserve work and show active and dirty flags. |
| Codex user copy v2, system copy v1, running v1 and an older client catalogue | Show both installations and the selected copy. Keep runtime and catalogue drift visible. Matching version with different bytes still fails. |
| Repeated hourly skips for dirty clones while a clean peer advances | Show each skipped clone as unresolved. Preserve edits and verify the peer separately regardless of aggregate exit status. |
| Source advances to B, apply fails, next run still sees B | Reading installed A reports drift. Unreadable bytes yield unknown. Only verified installed B clears install drift. |

Compare before/after state. No hook, background
poll, provider, service or per-prompt work. For the local evidence read,
accept exactly 1 MiB combined across both files and 500 observations.
Reject one extra byte or one extra observation without partial success.
Target under 100 ms and 16 MiB additional peak memory
on a warm filesystem. Record cold and warm sample counts, median and p95
blocking time, peak memory and failures. Measure the full valid bound. Keep no history in Keel.

## Future acceptance · separate approval required

Only after separate approval measure remote checks and timeouts. Future
tests must cover missing or duplicate notices, no event-driven access,
staging after offline recovery, competing writers and failed pointer
swaps. Preserve both writers’ work. Never replay a mutation blindly.
