# Compare one fleet handoff offline

A repository update can arrive while a user installation, a running
process or a client still uses older bytes. Run either example manually
from the Keel directory with the [synthetic target](../examples/compare/target.json)
and [observations](../examples/compare/split.json).

```sh
# Text
keel fleet compare --target examples/compare/target.json --evidence examples/compare/split.json --as-of 2026-01-01T00:00:30Z

# JSON
keel fleet compare --target examples/compare/target.json --evidence examples/compare/split.json --as-of 2026-01-01T00:00:30Z --json
```

Given a newer user copy of a coding CLI and an older system copy, when
the operator replays the example, the user copy matches. The system
copy, running process and client differ. The checkout has edits and an
active owner. The older clean row at the end cannot clear that hold.
Expect exit 1. Exit 0 means all five supplied observations matched the
pins within the time window. Live status always remains unknown.
Both examples write the report to stdout and leave stderr empty.
In text, look for `source: held (local_work)`. In JSON, check that
`source.status` is `"held"`, `replay` is true and `live_status` is
`"unknown"`. Omit `--as-of` to use the local clock.

## Prepare the two files

Use a trusted, locally registered target and a separate producer export.
Do not take the target or either filename from an event. Choose regular
files in trusted directories. Final symlinks fail. Both files together
may use at most 1 MiB. Supply at most 500 observations. Use version 1,
exact UTC seconds ending in Z and lowercase hexadecimal digests. Treat
invalid input as a failed comparison. No partial report is usable.

The producer resolves aliases and rejects ambiguous origins. Keep the
private mapping outside Keel. Compare the following three SHA-256
bindings from the target with independently observed values on each row.
For interoperability, hash the UTF-8 bytes of a compact JSON array of
strings in the indicated order, with no extra whitespace or newline.

| Field | Ordered inputs |
| --- | --- |
| origin_sha256 | Canonical service, owner and repository identity |
| ref_sha256 | For a branch, `branch` and the full destination ref. For review, `review`, base origin digest, full base ref, full base SHA, head origin digest, full head ref and full head SHA |
| scope_sha256 | Project, host, profile, component, scoped file-set ID, client and session ID |

Map only pre-approved aliases to the same canonical identity. If the
origin is ambiguous, report a failure.

Use the destination branch after a merge. Pin review heads separately.
A new review pin requires a new target. These opaque identifiers support equality
only. The reader cannot authenticate a file, resolve aliases or detect
a producer lying about identity. Use a trusted channel for both inputs.

The target pins the exact commit and Git tree (40 or 64 digits each),
a digest of scoped bytes including expected absences, the approved
artifact version and SHA-256, selected installation, loaded generation
and expected catalogue. Hash the same sorted tool names and schemas
on both sides. The target issuer sets `issued_utc` and a positive
`max_age_s`. Refresh the target through its owner when it expires.

## Read the observations

For each layer supply `binding`, `observed_utc` and exactly one reading
as shown in the fixture. Export a failure as `{"failure":"offline"}`.
Other reasons are `unknown`, `failed`, `ambiguous`, `unsupported` and
`stopped`. A newer failure supersedes an earlier success. Identical
duplicates are harmless. Equal-time conflicts and mixed identities
block a match. A future timestamp is unknown. Rows from before the
target or outside its age window are stale.

| Layer | Producer evidence |
| --- | --- |
| source | Use the PAK handoff at the read boundary. Carry the recorded local and remote heads, sync state and dirty flag. Include the separate verification result, actual tree and scoped content digest, and active ownership. Check staged, unstaged and untracked work. Never substitute cached lag or treat missing ownership as inactive. |
| user, system | Record the actual installed artifact in each scope and whether the operator's profile selects it. Recheck bytes after an uncertain install even when source stays fixed. |
| running | Record the artifact loaded by the observed instance and its generation. A file on disk cannot establish either. |
| client | Record discovery for the bound session and server generation. A process observation cannot establish rediscovery. |

Redact before export. Use only opaque bindings and measurements. Keep
the [Spec 09](specs/09-fleet-freshness.md) export separate. It cannot
supply this report alone. No Git, provider, profile discovery, sync
helper or scheduler runs. If a result is missing or differs, obtain
fresh evidence from the owner and rerun the same comparison. Preserve
active work. The result grants no authority to write or restart.
Stop using the command to withdraw the check.

## Verify the boundary

The [CLI tests](../tests/fleet_compare.rs) replay delayed and conflicting
observations, independently move target pins and generations, check
failed reads on both output streams, and exercise the exact byte and
row limits. Run `cargo test --offline --locked --test fleet_compare`.
Keep these files local. Nothing publishes a new Studio or MCP field.

### Verify errors

With the explicit `keel fleet compare` prefix, try a missing file and
then a stray positional argument. Repeat each check with `--json`.
The CLI suppresses paths, raw input, parser suggestions and underlying
errors. Neither failure returns a partial comparison.

| Failure | Exit | Text on stderr | JSON on stdout |
| --- | --- | --- | --- |
| Missing, unreadable or invalid input file | 1 | `keel: invalid or unreadable fleet comparison input` | `{"error":"invalid or unreadable fleet comparison input"}` |
| Malformed arguments, including a stray positional value | 2 | `keel: invalid fleet comparison arguments` | `{"error":"invalid fleet comparison arguments"}` |

The other stream stays empty. JSON is shown compactly. Exit 1 can also
mean a completed comparison found drift or incomplete evidence. Check
for a report on stdout before interpreting that exit as a finding.

### Measure a full read

JSON `comparison_us` measures file reads, validation and comparison in
microseconds. Measure the command separately for process startup, argument
handling and rendering. Use a new process per sample. For the maximum
fixture, keep the first five example rows, set both checkout flags false,
copy the approved artifact into the system and running rows and use the
target generation and catalogue. Repeat the five rows 100 times. Pad the
JSON with spaces to exactly 1 MiB including the target file. Replay at
the example time. Require five matches, no stderr and exit 0 each time.

The following development-build sample used a monotonic clock and
per-child peak resident memory on macOS. The first read used fresh
fixture files. No filesystem caches were evicted. Percentiles use the
nearest rank.

| Runs | Comparison median / p95 | Whole CLI median / p95 | Peak RSS | Failures |
| --- | --- | --- | --- | --- |
| First process (1) | 57.6 / 57.6 ms | 111.6 / 111.6 ms | 10,649,600 bytes | 0 |
| Warm (30) | 50.0 / 55.9 ms | 66.4 / 74.9 ms | 10,682,368 bytes | 0 |

An earlier uninstrumented build recorded 119.6 ms warm p95 end to end.
The local read target is 100 ms and 16 MiB additional memory. Whole-process
RSS includes the binary. These measurements do not guarantee startup
latency under other loads.
