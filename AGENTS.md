# AGENTS.md — Keel Engineering Harness

Before implementing a new Keel capability or changing a shared contract,
[check the spec and ADR](docs/specs/08-design-records.md). Reuse relevant records or
write, index and commit missing ones first. Verify approval before coding.
In the hub checkout, run `python3 scripts/check_keel_records.py --before NN`
from the infra root with the chosen spec number.

Keel is the single static Rust spine of a Personal Software Factory.
A deterministic test caps this file at 100 lines. See [README.md](README.md)
for the crate boundary, verification, and release process.

Context hub: [Keel guide](docs/context.md). In the full checkout, the infra hub also records shared decisions.

## Verification Gate (Run Before Finishing Any Change)

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

Never run `--release` builds unless explicitly asked or profiling binary size/speed.

## Hard Invariants (Enforced by Compiler & `tests/conformance.rs`)

1. **No blind sleeps or arbitrary waits.**
   - Never use `thread::sleep` or `tokio::time::sleep` in `src/` to wait for
     processes, sockets, files, or readiness.
   - Wait on definite OS/process dependencies (`waitpid`, pipe EOF, socket/HTTP
     readiness, `recv_timeout` on a real event channel, or OS memory-pressure
     signals).
   - Every safety timeout must come from an explicit typed config or policy
     constant with a stated rationale.
2. **Minimize layers; optimize for memory and startup speed.**
   - Keep one flat crate with narrow modules (`schema`, `process`, `probe`,
     `governor`, `inspect`, `doctor`). Add a layer only when two callers need it.
   - Keep dependencies minimal; do not pull in an async runtime (`tokio`) until
     a slice genuinely needs concurrent async I/O. Put future optional faces
     (`mcp`, `ui`, `voice`) behind Cargo feature flags.
   - Bound every file and subprocess read (`MAX_OUTPUT` / explicit byte caps) so
     oversized logs or configs never spike RSS.
   - Avoid unnecessary `.clone()`, intermediate `.collect()`, or formatting
     aggregate state when a narrow borrowed accessor suffices.
3. **Pure decision logic separated from OS probes.**
   - Schema validation, governor verdicts (`GREEN`/`YELLOW`/`RED`), and inspect
     parsers must remain pure functions testable offline with zero network,
     SSH, or OS side effects.
   - Isolate macOS/Linux differences behind small, explicit probe boundaries.
4. **Compiler-enforced safety.**
   - `Cargo.toml` denies `unsafe_code`, `unwrap_used`, `expect_used`, `panic`,
     `dbg_macro`, `todo`, and `unimplemented` in production code.
   - Use `#[expect(..., reason = "...")]` instead of `#[allow(...)]` for any
     audited exception, and pair any `unsafe` block with a `// SAFETY:` comment.
5. **Read-only by default; explicit consent for mutations.**
   - Never delete dirty Git worktrees, runtime state, or user data silently.
   - Every mutating command defaults to dry-run preview (`plan` / `--dry-run`)
     and emits a structured JSON receipt on `--apply`.
6. **Zero private estate leaks.**
   - Never place personal hostnames, tailnet names, usernames, client names, or
     secrets anywhere under `keel/`.
   - Keep `schema/fleet-v2.json` byte-for-byte in sync with `keel schema`.
7. **Deterministic tests over wall-clock flakiness.**
   - Every bug fix or invariant adds an offline 0/1 regression test in `tests/`
     (security and architecture invariants belong in `tests/conformance.rs`).
8. **First-time adopter UX & config-to-UI feedback loop.**
   - No manual terminal archeology: every new config field, credential file, or
     multi-host surface must ship a native dry-run-first setup/sync command
     (`keel onboard`, `keel fleet sync`, `keel tracing ...`) instead of forcing
     users to craft ad-hoc scripts or memorize internal paths.
   - Day-0 progressive disclosure: Rung 1 (single laptop, zero YAML) must work
     immediately; optional Rung 2–3 features (`tracing`, `agent_profiles`,
     `front_door`, `voice`) degrade cleanly with an explicit setup hint rather
     than false outage alarms.
   - Config-to-UI clarity: visually separate *host/service offline* from
     *sign-in or optional config needed*, and pair every drift or auth finding
     with one copyable native command or guarded `Plan -> Confirm` action.
   - Dogfood ratchet: agents and operators use `keel status`, `keel run -- ...`,
     `keel workers`, and `keel cleanup` for routine fleet work. Treat every
     recurring ad-hoc shell workaround as a UX bug and convert it into a
     deterministic `keel` subcommand.
