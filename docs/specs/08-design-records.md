# 08 · Preserve the design before implementation

Status — process requested by the owner. ADR-0009
records the decision. The repository check belongs to the parent hub.

## Before the first implementation edit

1. Find the capability in the [spec index](README.md). Read its governing
   decision. Check the proposed change against both records.
2. If either is absent, add it and update both indexes. Record the reason,
   alternatives, scope, owner, verification and reopening condition. Commit
   the missing design before implementation. Obtain required owner approval.
3. Cite the records and approval evidence in the implementation review.
   On completion, update the implementation evidence and remaining gaps.

## Local preflight

From the infra root run `python3 scripts/check_keel_records.py --before 07`
for the experiment runner. Replace 07 for another capability. An approved
spec has an Approved or Accepted roadmap status and an Accepted ADR.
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
