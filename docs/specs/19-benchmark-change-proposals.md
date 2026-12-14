# 19 · Benchmark-driven change proposals

Status — accepted by owner on 2026-12-14.
ADR-0020 covers an
offline lifecycle that turns verified [Spec 14](14-model-benchmarks.md)
regressions into cost-bounded, prior-hash-bound, reversible configuration
proposals. Owner acceptance and `scripts/check_keel_records.py --before 19`
clear Spec 19 / ADR-0020 under [Spec 08](08-design-records.md) for offline
isolated target implementation.

```text
Verified Spec 14 scorecard ─▶ Cost-bounded proposal ─▶ Owner decision log
     (pin & epoch valid)       keyed by (H0, Δ, E)     (reject or single-use grant)
                                                               │
                                                               ▼
                              Verified rollback ◀─── Isolated apply (H0 → H1)
                              (H1 → H0, keeps log)   (exact prior hash, no replay)
```

## Problem

[Spec 14](14-model-benchmarks.md) plans paired comparisons and scores
operator-supplied results with `keel benchmark score`. In the Phase 5
evaluation, the baseline scorecard recorded a per-case regression on `review`
(`3/3` baseline accepted vs `1/3` challenger accepted) that an aggregate summary
can obscure, and injecting a pin mismatch on one attempt produced `unverified = 1`
and `inconclusive = 1` while leaving exit code `0`.

Keel currently has no `proposals` or `rollback` command (`src/main.rs`) to turn
verified benchmark regressions into an owner-reviewed, reversible configuration
change. Without an explicit offline lifecycle:

- Valid regressions stay disconnected from bounded, auditable change proposals.
- Stale, incomplete, or pin-mismatched evidence could trigger ungrounded changes.
- Replayed or unguarded patches could overwrite newer state or erase prior
  owner rejections.

## Alternatives considered

1. **Manual triage only (status quo).** Operators inspect scorecards by hand and
   edit configuration files directly. Rejected because it provides no
   deduplicated proposal record, no spend ceiling check, no prior-hash guard,
   and no verified rollback audit trail.
2. **Automatic live promotion from aggregate scores.** Promote a challenger or
   revert a model automatically whenever overall acceptance moves. Rejected
   because aggregate scores hide per-case regressions (such as `review` `3/3` to
   `1/3`), and unverified or mismatched `Spec 14` pins invalidate comparisons.
3. **Unkeyed patch application.** Apply a configuration diff without binding it
   to an evidence digest, prior configuration hash, and single-use grant.
   Rejected because replayed patches or stale approvals can corrupt drifted
   state and lose rejection provenance.

## Scope and explicit exclusions

### In scope (offline lifecycle only)

- **Offline proposal generation** from verified [Spec 14](14-model-benchmarks.md)
  scorecard evidence, bounded by an explicit microdollar attempt ceiling and
  deduplicated by `(baseline_sha256, change_sha256, evidence_digest)`.
- **Append-only owner decision logging** preserving both rejections and
  single-use approval grants bound to `(key, prior_sha256, target_sha256)`.
- **Prior-hash-bound isolated apply** (`H0 -> H1`) on a local scratch or staged
  configuration file after validating current state, proposal integrity, and
  unconsumed grant status.
- **Verified rollback** (`H1 -> H0`) restoring exact prior bytes while retaining
  every historical decision and refusal event in the append-only audit log.

### Explicit exclusions

- **No live auto-promotion** or automatic routing changes in `keel`.
- **No host deployment**, SSH transport, fleet-wide sync, or provider network
  calls.
- **No unapproved implementation** in Rust source prior to owner approval under
  [Spec 08](08-design-records.md).
- **No cross-process lock service, remote authentication, or crash-recovery
  journal** in this initial offline scope; those require separate design and
  approval before any live use.

## Offline contract

### 1. Evidence validation and withholding

A proposal generator accepts only regular local JSON files (no symlinks, link
count `nlink == 1`, bounded reads consistent with Spec 14). Withhold proposal
emission (`withheld`) whenever any of the following holds:

- Evidence is missing, empty, malformed, or fails secret/path checks.
- Evidence is stale (for example `epoch` does not match the current active
  evidence epoch).
- Any [Spec 14](14-model-benchmarks.md) pin check fails (`unverified > 0`,
  `observed_config_sha256` or `observed_case_sha256` mismatch, or `inconclusive`
  comparison invalidating the target case), or paired denominators mismatch
  (`baseline_n != challenger_n`).
- No verified regression or qualifying improvement criterion is met for the
  target case.

Compute `evidence_digest` as the SHA-256 hex digest of the canonical compact
sorted JSON projection of the verified evidence.

### 2. Cost bounding

Every candidate change must declare `max_microdollars_per_attempt` as a strict
positive integer within the configured spend ceiling `CAP`:

`0 < max_microdollars_per_attempt <= CAP`

(In the Phase 5 rehearsal contract, `CAP = 250000` microdollars, i.e., `$0.25`
per attempt, and all totals remain bounded by `MAX_SAFE_INTEGER`.) Withhold
proposal generation (`withheld`) if `max_microdollars_per_attempt` is zero,
negative, missing, non-integer, or exceeds `CAP`.

### 3. Hash-keyed deduplication

Key every emitted proposal by the 3-tuple of 64-character lowercase SHA-256 hex
digests:

- `baseline_sha256`: SHA-256 of the canonical current configuration bytes (`H0`).
- `change_sha256`: SHA-256 of the canonical candidate change payload.
- `evidence_digest`: SHA-256 of the canonical verified evidence projection.

Repeating an identical request with the same `(baseline_sha256, change_sha256,
evidence_digest)` must return `deduplicated` and leave the stored proposal bytes
unchanged. If an existing proposal for that key differs byte-for-byte, fail
closed with a conflict error and write nothing.

### 4. Owner decision audit history

Maintain an append-only JSONL audit log recording every lifecycle event
(`reject`, `approve`, `refuse-prior`, `refuse-token`, `apply`, `rollback`) with
the observed `config_sha256` at the time of the event.

- A **rejection** decision records `action = "reject"` with the owner identity,
  decision identifier, and proposal key, and leaves the configuration untouched
  at `H0`.
- An **approval** decision records `action = "approve"` and issues a single-use
  grant binding `(owner, decision, key, prior = H0, target = H1)`.
- Neither apply, refusal, nor rollback may truncate, rewrite, or drop prior
  decision records from the audit log.

### 5. Exact prior-state verification and single-use grants

Apply (`H0 -> H1`) must default to dry-run preview unless explicit apply consent
is given, and must enforce all guards before mutating the target configuration:

1. Verify target, proposal, and audit paths are regular files (`!is_symlink()`
   and `nlink == 1`).
2. Verify `current_config_sha256 == grant.prior == key.baseline_sha256` (`H0`).
   If the current state has drifted (including `H1 != H0`) or the grant specifies
   any other prior hash, log `refuse-prior`, return `prior mismatch`, and make
   no write.
3. Verify the grant matches the stored proposal bytes, specifies the expected
   target hash `H1`, and has not already been consumed. Otherwise log
   `refuse-token`, return `invalid or consumed`, and make no write.
4. Write the canonical target bytes (`sha256 == H1`), mark the grant consumed
   before returning, and append `apply` to the audit log.

### 6. Verified rollback

Rollback (`H1 -> H0`) restores the exact prior configuration bytes (`sha256 ==
H0`) after verifying the current state matches `H1`, appends a `rollback` event
recording `prior = H1` and `config_sha256 = H0`, and keeps the consumed grant
marked invalid so it cannot be re-applied at `H0`. Both rejection and approval
decisions remain intact in the append-only audit log.

## Verification plan and required negative tests

### Phase 5 synthetic rehearsal contract

Any approved implementation must preserve the deterministic offline contract
verified by the Phase 5 rehearsal (`rehearse_p5.py`):

| Case | Condition | Expected outcome |
| --- | --- | --- |
| Missing evidence | Evidence absent (`null`) | Proposal `withheld`; no files mutated |
| Stale evidence | `epoch = 0` against active `epoch = 1` | Proposal `withheld`; no files mutated |
| Pin mismatch (Spec 14) | `observed_config_sha256` or `observed_case_sha256` mismatch (`unverified > 0`) | Proposal `withheld`; no ranking promotion |
| Over-budget ceiling | `max_microdollars_per_attempt = CAP + 1` (or `0`) | Proposal `withheld`; no proposal written |
| Duplicate request | Same `(baseline_sha256, change_sha256, evidence_digest)` | `deduplicated`; existing proposal bytes unchanged |
| Owner rejection | Decision 1 rejects proposal | `reject` logged; config stays byte-identical (`H0`) |
| Wrong prior hash | Apply with `prior = "0" * 64` or drifted state | `prior mismatch` (`refuse-prior`); config stays `H0` |
| Valid single-use apply | Decision 2 grant with `prior = H0`, `target = H1` | Config transitions `H0 -> H1` (`H1 != H0`); grant consumed |
| Replay at `H1` | Re-apply Decision 2 grant while config is `H1` | `prior mismatch` (`refuse-prior`); config stays `H1` |
| Verified rollback | Rollback from `H1` | Config restored byte-for-byte to `H0`; `rollback` logged; Decisions 1 and 2 preserved |
| Reuse after rollback | Re-apply consumed Decision 2 grant at `H0` | `invalid or consumed` (`refuse-token`); config stays `H0` |
| Unsafe fixture path | Symlink or hardlink (`nlink > 1`) on config, proposal, or audit | Fail closed before read/write |

### Rust gate (only after Spec 08 approval)

Once the owner approves Spec 19 and ADR-0020:

- Add offline Rust unit and integration tests under `keel/tests/` covering every
  row of the negative test matrix above, arithmetic overflow (`MAX_SAFE_INTEGER`),
  canonical hashing stability, dry-run default behavior, and `conformance.rs`
  invariants (no blind sleeps, no silent destructive writes, zero private
  identifiers).
- Run `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`,
  and `cargo test --locked`.
- Before any live or multi-process use beyond isolated scratch targets, also
  test cross-restart grant persistence, concurrent state modifications,
  interrupted writes, and authenticated operator authority.

## Ownership, rollback, and reopening

- **Owner:** The factory owner owns acceptance of the specification, spending
  caps, and future live authority; Platform owns the offline proposal, apply,
  and rollback implementation; Evaluation owns scorecard thresholds and negative
  fixtures.
- **Rollback of this capability:** While `Proposed`, there is no runtime code
  to revert. Once implemented, withdrawing the `proposals` and `rollback`
  commands leaves `keel benchmark plan`, `keel benchmark score`, and existing
  fleet profiles untouched.
- **Reopening conditions:** Reopen this specification and ADR-0020 if the
  [Spec 14](14-model-benchmarks.md) evidence schema or pin contract changes, if
  multi-process or cross-host persistence and locking are introduced, if
  authenticated remote approvals are needed, or if spend-cap rules change.
