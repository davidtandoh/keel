# Overview v1 verification receipt

Date — 2026-12-21. Candidate — uncommitted changes on
`keel-ui/overview-v1-impl`, based on `c0c5c52`.
Scope — [Spec 43](specs/43-overview-page-v1.md) and
ADR-0044.
No commit, push, merge or deployment was performed.

## Results

| Check | Result |
| --- | --- |
| `python3 scripts/check_keel_records.py --before 43` | PASS: 43 specs, 44 decisions |
| `python3 scripts/check_keel_records.py` | PASS: 43 specs, 44 decisions |
| Record-checker unit suite | PASS: 8 tests |
| `pnpm run typecheck` | PASS |
| `pnpm exec vitest run` | PASS: 40 files, 623 tests, zero failures |
| Overview component file | PASS: 93 tests |
| Explicit single-machine Overview cases | PASS: 20 tests |
| Explicit multi-machine Overview cases | PASS: 26 tests |
| Shared Overview regressions | PASS: 47 tests |
| `pnpm run lint` | PASS |
| `pnpm run build` | PASS: embedded brotli 288,051 bytes (281.3 KiB), below 650 KiB |
| `cargo test --locked --offline --test ui_bundle` | PASS: 3 tests; includes budget, offline assets and private-identifier checks |
| Overview Playwright smoke suite, installed Chrome | PASS: 3 tests (Day-0 preview, doctor refresh, dispatch preview without auto-confirm) |
| `git diff --check` | PASS |

The production build retains Vite's advisory warning about a chunk larger
than 500 kB. The baseline already has a 683,604-byte main JavaScript chunk.
The candidate main chunk is 688,165 bytes. The enforced compressed bundle
budget passes. No bundle threshold was raised.

The only Rust change is generated `ui-dist/assets.rs`. No engine Rust source
was edited. The focused bundle suite was run because this generated file changed.

## Environment and reproduction

The installed launcher is pnpm 11.9.0; the project requests pnpm 10.24.0.
Its automatic version download failed. These session-only settings used the
installed launcher and existing dependencies without install or manifest edits:

```sh
export PNPM_CONFIG_PM_ON_FAIL=ignore
pnpm --config.verify-deps-before-run=false run typecheck
NODE_OPTIONS=--no-experimental-webstorage pnpm --config.verify-deps-before-run=false exec vitest run
pnpm --config.verify-deps-before-run=false run lint
pnpm --config.verify-deps-before-run=false run build
```

Node 26 exposes native web storage that interferes with jsdom. The Vitest
invocation disables that runtime feature; no test assertions were bypassed.

The first browser attempt could not bind the sandbox's loopback port. The
permitted retry found no bundled Playwright Chromium executable. A temporary
configuration outside the repository selected installed Chrome, retained the
repository's test suite and preview server, and passed all three tests.
No browser or dependencies were installed. The default bundled-Chromium run
is not claimed as passing.

## Regression review

K03 tests exercise worker-only requests, matching and unrelated decisions,
independent worker/decision resolution, stale retained requests, duplicate
worker rows, equal PIDs on different hosts and factory filtering. Decisions
exposes worker-only navigation; Workers' additional-decisions count excludes
those worker-only requests. Existing WorkerDock stale-action guards pass.

Mode tests cover stop precedence and clear, retained source failures,
restricted autonomous actions, pressure, network core failures and missing
coverage, unavailable host worker counts, sync planning and host selection.
Existing tests protect cold swap, unknown lifecycle failure, proposal routing,
keyboard behavior, setup progression and guarded actions.

Changed existing assertions implement the canonical contract:

- Header time is source-qualified UTC instead of an unqualified newest
  network/decision timestamp. Counts remain asserted.
- Remote Capacity uses fleet cause wording instead of the local-only reason.
- Pressure-only Capacity says under pressure instead of Ready; connectivity
  and the local governor's admission remain independently tested.
- A collapsed rail with two declared hosts must request network evidence.
  The existing single-machine eight-request test still passes.
- The App healthy fixture explicitly opens its fake event stream before it
  expects All clear. Disconnection has separate negative tests.

No test was removed. No stale action, unknown-worker or recovery assertion
was weakened to obtain a pass.

## Exact overlap with pending work

Overlap is assessed against the file lists supplied with this task, not a
fresh remote inspection. Pending PRs were not fetched, merged or rebased.

| Pending change | Shared paths | Integration action |
| --- | --- | --- |
| Admission state | `keel/docs/specs/README.md` | Retain both roadmap edits. No overlap in `keel/src/ui.rs`, `control.rs`, `advise.rs`, `doctor.rs`, `governor.rs`, `main.rs`, `mcp.rs` or `run.rs`. Overview consumes `stopped` and `resource_admission`; verify against that change's warm-cache and fail-closed control behavior. |
| Worker freshness | `keel/ui-src/src/views/Overview.tsx`, `Overview.test.tsx`, `keel/ui-src/src/console/store.tsx`, `keel/docs/specs/README.md`, regenerated `keel/ui-dist/` | Reconcile stale/partial roster notes, subline/count guards and store retention together. Keep needs-captain `warn`; pure waiting is neutral under the later Spec 44 OQ-1 decision. Preserve both test sets and regenerate the bundle after source reconciliation. |

This change does not edit the worker-freshness change's `keel/src/ui.rs` or
`keel/src/workers.rs`.
Generated output includes the asset table, index HTML, budget manifest,
hashed main CSS/JS and terminal JS, compressed variants, and regenerated gzip
assets. Resolve generated overlap by rebuilding, never by combining bundles.

## Remaining acceptance

Both automated modes pass. **Full Overview v1 page acceptance remains open.**
No live single-machine or two-machine operational acceptance was performed.
The browser smoke suite uses routed API fixtures, not a live fleet.

Spec 43 records remaining backend integration: producer observation times and
age expiry, remote admission/control evidence, external stop event delivery,
and a read-only sync-status projection. The admission-state and
worker-freshness changes must be integrated and verified; their behavior is
not established by these UI fixtures.

Run the spec's live onboarding, worker input/resolution, stop/clear, failed
scan/recovery and sync cases on authorised isolated machines. Record both
single-machine and multi-machine results before captain sign-off. Do not
check off the page or claim deployment from this receipt.

## Playbooks followed

`apply-playbooks v2`: repository scripts define format, type, test and build
checks; pinned application dependencies were reused. Consumer-boundary tests
check stale and incomplete evidence. No telemetry exporter or paging change
was made. Existing guarded plans remain the action pattern.
Playbook updates proposed: None.
