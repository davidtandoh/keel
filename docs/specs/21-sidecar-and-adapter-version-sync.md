# 21 · Sidecar and adapter drift, safety preflight, and owner delegation

Status — Implemented

Both slices shipped under ADR-0022.

```text
Pin truth (components.lock v2 / mise.toml / profile) + fleet.yaml + keel adapter
                                  │
                                  ▼ (read-only bounded probes)
                       keel component check-pins
        (in_sync | version_drift | commit_drift | source_drift | hotfix)
                                  │
                  plan_sha256     ▼ (dry-run default; --apply receipt only)
        keel component sync --execute --plan-hash <sha>
                                  │
        Safety preflight (active workers + disk + Spec 15/20 health)
                                  │
        Delegate to native host owner (mise | method_kit | external_cli | wrapper)
                      ─▶ post-probe verify ─▶ before/after receipt
```

## Problem and motivation

Off-the-shelf tools already install and pin cross-platform CLIs (`mise`,
Homebrew) and manage stateful service generations (`agent-kit observe`,
OS service wrappers). Re-implementing package-manager install drivers inside
Keel's compiled Rust binary duplicates lockfiles and forces Rust releases
whenever packaging quirks change.

What generic installers do **not** know is your fleet's runtime safety and
origin state:

1. Whether a CLI, sidecar, or adapter matches the expected version, commit SHA,
   and source origin (`upstream` vs maintainer `fork`) across every host, or is
   running an unmanaged local hotfix.
2. Whether a host configures an adapter (`keel adapter`: `omnigent`, `t3code`,
   `herdr`) whose underlying binary or service has drifted across the fleet.
3. Whether active coding workers, active worktree leases, disk starvation, or
   `Red` / pressured host health make restarting or swapping a tool unsafe right
   now.

## Alternatives considered

1. **Build custom install drivers (`uv_tool`, `brew`/`apt`/`npm`, `git_checkout`)
   and a custom rollback engine in `component.rs`.** Rejected: duplicates `mise`
   and `agent-kit` lifecycle mechanics and couples external packaging quirks to
   Keel releases.
2. **Use `mise` and shell scripts alone with no Keel awareness.** Rejected:
   `mise` cannot check active worker leases, Spec 15/20 host health, adapter
   pin alignment, or multi-host origin drift (`upstream` vs `fork`).
3. **Read-only drift + origin verification + worker-safe preflight + thin owner
   delegation.** Keeps installation and rollback inside native host owners while
   Keel focuses strictly on cross-host drift, origin truth, and safe gating.

## Non-goals

- Custom `uv`, `brew`, `apt`, `npm`, or `git checkout` installers inside Keel.
- Custom multi-host rollback engine (delegate rollback to `agent-kit`
  generations, `mise`, or `release_archive` `.bak` restoration).
- Cloud IaC provisioning, Kubernetes cluster scheduling, arbitrary shell lines in
  YAML, or interactive `sudo`.
- Source edits under `keel/src/` before explicit owner approval under ADR-0009.

## Pillar 1 · Minimal pin contract (`components.lock` v2)

Keep `schema_version: "1"` unchanged and add `schema_version: "2"` with strict
`deny_unknown_fields` validation and symlink checks:

1. **Pin & selectable `upstream | fork` origin:**
   - `track`: `"upstream"` (default) or `"fork"`.
   - `upstream`: canonical upstream release or repository URL (v1 `source` maps
     to `upstream`).
   - `fork`: optional maintainer fork URL; setting `track: "fork"` without a
     valid `fork` URL (or `fleet.yaml` override) **fails schema validation** and
     never falls back to `upstream`.
   - Private `fleet.yaml` `source_override`: allows overriding `track` and `fork`
     per component without editing shared starter lockfiles.
   - `version` (semver or 40-hex SHA) plus optional `commit` (40-hex SHA) and
     `sha256` (64-hex digest for release archives).
2. **Scoped applicability & read-only probe:**
   - `applies_to`: optional host filter (`profiles`, `os`, `capabilities`, and
     `adapter`, e.g. `glass=omnigent` or `glass=t3code`).
   - `probe`: bounded read-only verification (`command` from allowlist or
     `http_health` loopback URL, timeout `<= 5 s`).
3. **Thin `owner` pointer (never inline shell):**
   - Each platform target names a built-in owner tag only:
     `release_archive` (existing SHA-256 verified binary swap), `mise` (local
     `mise install <pkg>@<ver>`), `method_kit` or `external_cli` (the declared
     `upgrade.<target>.apply` command), or `wrapper` (the declared wrapper, or
     `/usr/local/sbin/fleet-upgrade-<name>` by convention).
   - Keel may also import/read pin values from an existing `mise.toml` or
     `serve_profile.json` so operators keep one source of truth.

See [the public example lockfile](../../examples/components.lock.example.yaml).

### Upgrade descriptors

A component declares how each host class upgrades it under `upgrade`, keyed
like `owners`. `keel upgrade` and `component sync --execute` read the same
steps. Commands are argument lists. Keel rejects shells, interpreters, `sudo`
and unknown placeholders.

| Field | Meaning |
| --- | --- |
| `apply` | Mutating command. It must pass `{ref}`. |
| `checkout` | Git checkout that fast-forwards to the requested commit. |
| `wrapper` | Absolute path that `sudo -n` permits for one commit argument. |
| `preflight` | Read-only check that must pass on every host before any apply. |
| `verify`, `commit_path` | Independent evidence of the installed commit. |
| `state_path` | Directory where a queued apply publishes `<job>/result.json`. |
| `rollback` | Hint shown after a failure. Keel never runs it. |

Declare exactly one of `apply`, `checkout` or `wrapper`. A `method_kit` or
`external_cli` owner without a declared `apply` blocks `--execute`. The earlier
owner name `agent-kit` still loads as `method_kit`.

## Pillar 2 · Cross-host drift, adapter alignment, and visibility

1. **Per-host classification (`keel component check-pins`):** classify each
   matching `(host, component)` pair into:
   - `in_sync`: version, commit/digest, and active origin match selected `track`.
   - `version_drift` / `commit_drift`: observed semver or commit differs.
   - `source_drift`: observed repository/package origin differs from selected
     `upstream` or `fork` URL.
   - `unmanaged_hotfix`: running generation/package fails manifest parity
     against its pinned artifact.
   - `missing` / `unavailable_host`: absent required component or unreachable host
     (kept distinct from clean).
2. **Adapter pin alignment (`keel adapter check`):** cross-checks active
   `glass`, `session_backend`, `front_door`, and `voice` adapters against their
   matching pins when a lockfile is configured.
3. **Decisions & Studio surfacing:** feeds bounded counts, drifted hosts, and
   copyable native owner commands into `keel decisions` and Studio (`< 5 ms`
   pure evaluation over cached probes; zero live SSH fan-out on UI requests).

## Pillar 3 · Safety preflight gate & thin owner delegation (`keel component sync`)

1. **Three clear authority modes:**
   - Default dry-run: emits the per-host drift plan, resolved `(source_track,
     source_url)`, native owner command per host, and deterministic `plan_sha256`.
   - `--apply` (unchanged): writes the remediation plan receipt locally without
     mutating hosts.
   - `--execute --plan-hash <sha>`: enforces all-host **safety preflight** first
     (matching `plan_sha256`, zero active worker leases blocking a service
     restart, healthy `min_free_disk_gb`, non-`Red` [Spec 15](15-host-health.md)
     / [Spec 20](20-host-housekeeping-and-yellow-admission.md) health, valid
     prereq checks), then invokes each host's native owner in `Station ->
     LinuxWorker -> Laptop` order.
2. **Fail-closed verification:** runs `probe` after each host completes, halts on
   first failure before later hosts, and writes a JSON receipt under
   `~/.keel/receipts/` recording `old_ref`, `old_source_url`, and the native
   owner's rollback hint (e.g. previous `agent-kit` generation or `mise` pin).

## Phased implementation slices (gated on ADR-0009 approval)

- **Slice 1 (Read-only Drift, `upstream | fork` Origin, & Adapter Alignment):**
  v2 schema + external pin import, `source_drift` & `unmanaged_hotfix` checks,
  `keel adapter check` alignment, and `keel decisions` / Studio summary.
- **Slice 2 (Safety Preflight Gate & Thin Owner Delegation):**
  worker-lease/health preflight gate, `--execute --plan-hash` delegation to
  `release_archive` / `mise` / `method_kit` / `external_cli` / `wrapper`, post-probe verify, and
  before/after receipt.

## Budgets and acceptance cases

| Surface | Budget | Enforcement & failure behavior |
| --- | --- | --- |
| Lockfile parse + drift eval | `<= 1 MiB` file, `< 5 ms` eval | Strict `deny_unknown_fields`; refuse symlinks and missing `fork` URLs |
| Per-host probe / preflight | `<= 5 s` per host (`<= 30 s` total) | Unreachable hosts report `unavailable_host` and block `--execute` |
| Delegation timeouts | Bounded per owner (`<= 900 s` / `<= 7200 s` cold) | Halt fail-closed on first host failure; no blind sleeps |

| Case | Condition | Expected outcome |
| --- | --- | --- |
| v1 compatibility | `schema_version: "1"` under `list`/`verify`/`install` | Behavior unchanged; legacy `source` maps to `upstream` |
| Fork track missing URL | `track: fork` without `fork` URL or `fleet.yaml` override | Fails validation; never silently falls back to `upstream` |
| Origin mismatch | Host runs `upstream` while lock selects `track: fork` | Classified `source_drift`; copyable switch command emitted |
| Active worker / Red host block | Target host has active worker lease or `Red` health | Safety preflight refuses `--execute` before any host mutation |
| Plan hash mismatch | Fleet changes between dry-run and `--execute --plan-hash` | Refused pre-mutation with non-zero exit |
| Fail-closed delegation | `Station` succeeds, `LinuxWorker` post-probe fails | Halts immediately; `Laptop` untouched; receipt logs `old_ref` |
| Adapter alignment | `fleet.yaml` selects `glass.adapter: t3code`, binary missing | `keel adapter check` and `check-pins` flag mismatch |

## Ownership, rollback, and reopening

- **Ownership:** Owner approves Spec 21 / ADR-0022 before implementation starts;
  Platform owns pin readers, probes, and safety-gated delegation; Evaluation
  owns offline conformance fixtures and negative tests.
- **Rollback:** Zero `keel/src/` changes while `Proposed`; once implemented,
  `schema_version: "1"` and receipt-only `--apply` preserve prior behavior.
- **Reopening conditions:** Reopen if a critical host tool lacks a native owner
  or if external lockfile readers need additional formats.
