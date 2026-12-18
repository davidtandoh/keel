# 08 · Preserve the design before implementation

Status — Implemented

The parent hub enforces the record check requested by the owner under ADR-0009.

## Before the first implementation edit

1. Find the capability in the [spec index](README.md). Read its governing
   decision. Check the proposed change against both records.
2. If either is absent, add it and update both indexes. Record the reason,
   alternatives, scope, owner, verification and reopening condition. Commit
   the missing design before implementation. Obtain required owner approval.
3. Cite the records and approval evidence in the implementation review.
   On completion, update the implementation evidence and remaining gaps.

## Local preflight

Before a new implementation, run `python3 scripts/check_keel_records.py --before NN`
from the infra root. Replace `NN` with the two-digit spec number. This check
requires an Approved or Accepted roadmap status and an Accepted ADR.
Implemented records describe existing work and do not approve new scope.
Record the owner's approval reference before updating the roadmap. A
passing check alone cannot grant approval. Existing fixes within scope
can cite their records directly.

Run `python3 scripts/check_keel_records.py` to check link integrity only.
The static checks workflow runs this mode on pull requests. It accepts
proposals. Neither command installs a hook or contacts a service.

## Verification contract

A local check should resolve the chosen spec and its indexed decision.
A proposed ADR must not clear the pre-implementation check. The ordinary
repository gate must allow reviewable proposals while failing on missing
records, mismatched numbers, duplicates or unindexed specs. Use repository
files only. Do not run on session start, prompt submission or tool calls.

Test both modes with fixtures. A reviewer checks scope, approval and commit
order. Link integrity cannot establish these facts. A standalone export
needs local copies of the decisions before dropping the parent hub.
