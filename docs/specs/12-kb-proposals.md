# 12 · Knowledge-base proposal status

Status — Implemented

The owner requested this read-only view under ADR-0013.
Show the result of the last PAK check in Method JSON, the terminal and
Studio. Do not require a fleet file, Firstmate or an installed KB.

Read at most 64 KiB from the local `~/.keel/kb-proposals.json` snapshot.
Validate version, timestamp and up to 256 unique identifiers. Use a closed
set of decision and transfer states. No content, paths, titles or approval
controls belong in the projection. Use the existing Method cache.
Expose missing, invalid, partial, failed and older-than-one-day observations.
Never present these as a verified empty inbox.

Test valid pending and approved records, stale or malformed snapshots,
duplicates, oversize and privacy boundaries offline. Exercise the Studio
inspector with a mixed queue. Retain the existing Markdown queue.

## Verification

Use an empty snapshot for each check. A current, complete local or shared
scan shows zero pending and zero approved. For a stale, partial or
unavailable scan, verify that the terminal and Studio show the warning
and unknown totals. Studio must omit the empty inbox message.

Repeat with a locally approved proposal whose transfer failed. Check that
the warning precedes the observed counts and that the approval and
transfer failure remain visible separately.
