# Keel CLI, Config & API Reference

Deep reference for the `keel` binary, `fleet.yaml` (`schema_version: "2"`), guarded Studio HTTP routes, and local specification documents. For installation and progressive adoption, see [ADOPTION.md](../ADOPTION.md).

## Core Diagnostics, Admission & Housekeeping

Every diagnostic command accepts `--config <fleet.yaml>` and `--json`. Without `--config`, local probes run against the current machine using default thresholds. JSON output can include hostnames and workspace paths; keep raw probe output private. See the [security model](security-model.md) for input and probe bounds.

| Command | Scope | Behavior & Output |
| --- | --- | --- |
| `keel status [--config fleet.yaml] [--json]` | Local host + declared SSH hosts | OS, architecture, hostname, RAM, swap, free disk headroom, and tool versions. |
| `keel doctor [--config fleet.yaml] [--lock components.lock.yaml] [--json]` | Local host + optional manifest/lock | Pass, warning, or failure checks with repair hints inside a 5-second budget. Exits nonzero on failure. |
| `keel governor status [--config fleet.yaml] [--json]` | Local host | Admission state (`GREEN`, `YELLOW`, `RED`), reasons, cold-swap vs active-pressure calibration, `soft_yellow_eligible`, worker idle timeout, and `allow_background_spawns`. |
| `keel inspect [--config fleet.yaml] [--full] [--clean [--dry-run \| --apply]] [--json]` | Local + SSH hosts | Managed worktree metadata, dead Codex project paths, allowlisted cache sizes, generation candidates, and macOS markers. `--clean --apply` executes allowlisted cleanup. |
| `keel housekeep [--config fleet.yaml] [--host ID \| --all-hosts] [--tier observe \| safe] [--dry-run \| --apply] [--json]` | Local or fleet hosts | Tiered bounded host housekeeping (Spec 20): Tier 0 observe, Tier 1 safe auto-reclaim of allowlisted caches/stale leases (`--tier safe --apply`), Tier 2 proposals for large DBs or dirty worktrees. |
| `keel watch [--config fleet.yaml] [--state-out state.json] [--once] [--json]` | Local host | Publishes governor verdict and OS pressure atomically. Refreshes every 10 minutes and on stdin newline unless `--once` is passed. |
| `keel stop [--status \| --pause \| --block-new --reason TEXT \| --revoke-l3 \| --clear] [--json]` | Local `~/.keel/control.json` | Emergency stop flags governing routing, worker spawns, and guarded console actions. |
| `keel slo status [--config fleet.yaml] [--json]` | `~/.keel/receipts/` + milestone ledgers | 30-day delivery (85% success, <=2% false completion, <=5% no progress) and safety burn-rate alerts; advises L2 vs L3 autonomy. |
| `keel network [--config fleet.yaml] [--json]` | Declared hosts | Reads saved network connectivity samples on declared hosts without modifying DNS, routes, or Tailscale. |

### Governor Thresholds & Graduated Yellow Admission

Default resource thresholds use powers of 1024 for disk and swap:

- **RAM:** Warning (`YELLOW`) at 85% used, critical (`RED`) at 95% used.
- **Swap:** Warning (`YELLOW`) above `max_swap_mb` (default 1024 MiB), critical (`RED`) above 3072 MiB. When RAM and disk are healthy and the OS reports no active memory pressure (`cold swap`), Keel uses a higher cold-swap ceiling before marking `RED`.
- **Disk:** Warning (`YELLOW`) below `min_free_disk_gb` (default 20 GiB), critical (`RED`) below 10 GiB.
- **Missing measurements:** Rendered as `null` in JSON and evaluated conservatively as `RED`.

---

## Setup, Hosts, Schema & Adapters

| Command | Behavior |
| --- | --- |
| `keel init --profile laptop\|station\|worker [--output fleet.yaml] [--apply] [--force] [--json]` | Generates a calibrated `fleet-v2` manifest. Assigns Rung 1/2/3, sets default worker limits (2 up to 18 GiB RAM, 3 above 18 GiB, 4 from 32 GiB), reserves 25% of free disk (5–20 GiB), and enables macOS Spotlight exclusions. |
| `keel onboard [--profile ...] [--tracing-host ...] [--kb-dir kb] [--output fleet.yaml] [--dry-run \| --apply] [--json]` | Day-0 setup with optional tracing topology and knowledge-base scaffold. `keel onboard init --rung 1 --workspace .` scans local repos and tools. |
| `keel host list [--config fleet.yaml] [--json]` | Lists host IDs, profiles, connection kinds, capabilities, and primary roles. |
| `keel host probe [--config fleet.yaml] [--host ID] [--json]` | Probes one or all declared SSH hosts (host-key updates, shared sockets, and forwarding disabled). Exits nonzero if any probe fails. |
| `keel host add --config fleet.yaml --id ID --profile PROFILE --ssh HOST [--capability CAP...] [--apply] [--json]` | Validates and previews a new host entry. `--apply` writes `fleet.yaml` and saves `fleet.yaml.bak`. |
| `keel adapter list\|check\|render --config fleet.yaml [--json]` | Inspects all six adapter slots (`glass`, `knowledge`, `front_door`, `voice`, `secrets`, `previews`), verifies local prerequisites, and flags policy violations. |
| `keel adapter preview-route --config fleet.yaml --branch BRANCH --port PORT [--json]` | Prints a `tailnet-only` `tailscale serve` preview command for ports 1024–65535 with safe branch validation. |
| `keel schema [--output path]` | Prints or writes the canonical `fleet-v2` JSON Schema ([`schema/fleet-v2.json`](../schema/fleet-v2.json)). |
| `keel export --config fleet.yaml --public [--output path] [--json]` | Strips private hostnames, identities, and paths to emit a reusable `stack_version: 1` recipe. |
| `keel eject [--config fleet.yaml] [--apply] [--json]` | Previews or unregisters Keel-owned local launchd/systemd units and direct `keel hook` entries while preserving repos, Git history, skills, and knowledge records. |
| `keel completions <bash\|zsh\|fish>` | Prints shell completion scripts. |

---

## Workers, Sessions, Dispatch & Durable Loops

| Command | Behavior |
| --- | --- |
| `keel workers [--config fleet.yaml] [--host ID] [--json]` | Samples local or SSH processes (4s timeout, up to 32 workers per host) without requiring a fleet file locally. |
| `keel sessions list\|search\|read [--json]` | Scans up to 64 recent local transcripts per verified harness (Codex CLI, Claude Code, Antigravity), redacting credential patterns. `search` takes a query; `read <id> --from N --to M --max-bytes B` paginates turns. |
| `keel worktree lease\|list\|release\|prune` | Manages isolated Git worktree leases under `$HOME/.keel/worktrees/`. Mutations require `--apply`; `release` refuses dirty worktrees. |
| `keel dispatch <envelope.md> --config fleet.yaml [--apply] [--json]` | Verifies a verbatim task envelope and previews or records admitted worker dispatch. |
| `keel route --config fleet.yaml [--factory ID] [--workload standard\|heavy] [--floor 40] [--json]` | Selects a reachable host with a non-blocked governor and a signed-in account above the quota floor. |
| `keel pipeline ...` | Inspects declarative stage pipeline presets and typed gates. |
| `keel loop start\|list\|status\|feed\|tick\|pause\|resume\|run` | Manages durable milestone ledgers under `$HOME/.keel/milestones/<id>/` (`events.jsonl`, atomic `state.json`, `loop.lock`). Enforces quota floors, opposite-vendor review, locked globs, and a 3-strike breaker. Never advances `main`. |
| `keel jobs list\|logs <id>\|cancel <id> [--json]` | Inspects or cancels detached background jobs stored under `~/.keel/jobs/<id>/` (with automatic credential redaction on log reads). |
| `keel factory list\|doctor <id>\|status <id> --config fleet.yaml [--json]` | Audits project-scoped factories, `ai_dlc.mechanism` prerequisites (`keel-native`, `anthropic-harness`, `google-spec`, `aws-aidlc`, `poteto`, `custom`), verification commands, and recommended routes. |
| `keel accounts [--config fleet.yaml] [--json]` | Checks sign-in state and tracing/instruction markers across declared `agent_profiles` or discovered local `.claude-*` / `.codex` directories. |
| `keel coordinators [--config fleet.yaml] [--json]` | Audits coordinator checkout, instruction, session, account, and quota-floor hygiene. |
| `keel decisions [--config fleet.yaml] [--operator-evidence] [--json]` | Returns the unified severity-ranked attention queue (shared contract with Studio). |

---

## Method, Knowledge, Experiments & Improvement

| Command | Behavior |
| --- | --- |
| `keel method [--config fleet.yaml] [--json]` | Inspects installed harness instructions, rules, hooks, and bounded local skill telemetry across Codex, Claude Code, and Antigravity. |
| `keel method sync --source <dir> [--harness all\|claude\|codex] [--target-dir <dir>] [--apply] [--json]` | Previews or applies managed instruction blocks (`AGENTS.md`, `CLAUDE.md` + `rules/`, `~/.gemini/GEMINI.md`) while preserving text outside managed markers. |
| `keel method telemetry --local [--json]` | Exports bounded per-host skill activation counts and timestamps. |
| `keel kb query <q> --kb-dir <dir> [--repo NAME] [--max-tokens 1024]` | Runs local BM25 search over `git-markdown-fts` records (`DEC-YYYY-NNN`, `LES-YYYY-NNN`), capped at 64 KiB per note. |
| `keel kb propose\|approve\|curate --kb-dir <dir>` | Queues (`proposal-first` / `auto-staged`), approves (`--apply`), and audits (`--stale-days 90`) Markdown knowledge records with secret scanning before publication. |
| `keel backpass --traces <file> --skills-dir <dir> [--dead-days 30] [--json]` | Scores offline sanitized receipts for dormant skills, high-friction skills (>=1.5x cohort retry/block mean), model drift, and repeated notes (`Fact:`, `Lesson:`, `Skill:`, `Rule:`). |
| `keel backpass hygiene --config fleet.yaml [--method-root <dir>] [--json]` | Read-only L0 instruction and skill review proposing oversized-instruction trims and dormant skill pruning. |
| `keel backpass ingest-traces --config fleet.yaml [--project NAME] [--apply] [--json]` | Extracts frozen findings from non-OK or high-retry traces into `~/.keel/frozen-findings.jsonl`. |
| `keel backpass ratchet\|eval [--json]` | Ranks frozen findings into structural guards (code guards, lint rules, conformance tests, then prose). |
| `keel advise [--config fleet.yaml] [--local-only] [--operator-evidence] [--json]` | Assembles a bounded packet combining host health, drift, skill hygiene, and knowledge proposals without modifying files or calling an LLM. |
| `keel experiment plan --case <case.json> [--json]` | Plans a randomized (`off`/`on`), cost-bounded paired experiment for one optional component without launching workers. |
| `keel benchmark plan --suite <suite.json> [--json]` | Previews paired baseline vs challenger model/harness comparisons and spend ceilings. |
| `keel benchmark score --suite <suite.json> --results <results.json> [--json]` | Compares supplied attempt receipts against a recomputed plan (pass rate, median wall time, spend per accepted result, rework). |
| `keel proposals propose\|show\|approve\|reject\|apply --store <dir> --config <file>` | Hash-keyed offline change proposals (Spec 19) gated by a criterion (`regression` or `improvement`), spend cap, and single-use owner approval grant. |
| `keel rollback --store <dir> --config <file> --grant <grant.json> [--apply] [--json]` | Previews or restores the exact prior bytes from an applied proposal's grant receipt. |
| `keel report --receipts-dir <dir> [--html-out path] [--json]` | Aggregates session, PR, task, governor, cleanup, and backpass receipts into a Factory Yield Card. |

---

## Fleet Operations, Hooks, Tracing, MCP & Studio UI

### Hooks, Replay & MCP

- **Hook gate:** `keel hook pre-tool|post-tool|stop [--ring-buffer path.jsonl]` reads up to 256 KiB JSON on stdin (e.g., `{"tool_name":"Bash","tool_input":{"command":"git status"}}`), enforces command policy without shell expansion, and exits `0` (allow) or `2` (block). Optional `--ring-buffer` records up to 200 redacted events (4 MiB max).
- **Hook replay:** `keel replay hooks --fixture <path.jsonl> [--json]` replays up to 4 MiB of recorded hook events against current policy.
- **Read-only MCP server:** `keel mcp [--config fleet.yaml]` serves newline-delimited JSON-RPC over stdio exposing `keel_status`, `keel_doctor`, `keel_inspect`, `keel_governor_status`, `keel_advise`, `keel_decisions`, `keel_housekeep`, `keel_workers`, `keel_proposals`, `keel_sessions_list`, `keel_sessions_search`, and `keel_sessions_read`.

### Fleet Rendering, Sync, Tracing & Backups

| Command | Behavior |
| --- | --- |
| `keel plan --config fleet.yaml [--state-dir .keel] [--json]` | Previews rendered host policies, tracing env/unit files, and harness snippets. |
| `keel apply --config fleet.yaml --state-dir <dir> [--dry-run \| --apply] [--json]` | Atomically writes rendered artifacts with `.bak` backups and `receipts/apply-latest.json` (64-bit FNV-1a `config_digest`). |
| `keel fleet sync --config fleet.yaml [--dry-run \| --apply] [--json]` | Previews or reconciles profile directories, macOS Spotlight markers, method rule projections, and tool drift hints across SSH hosts. |
| `keel fleet compare --target <file> --evidence <file> [--json]` | Offline comparison of target revisions against exported host evidence ([fleet compare guide](fleet-compare.md)). |
| `keel fleet deploy-self --config fleet.yaml [--host ID] [--binary path] [--apply] [--json]` | Deploys a SHA-256-verified `keel` binary over SSH stdin (or builds remotely for cross-platform targets) with atomic replacement. |
| `keel component list\|verify\|check-pins\|sync\|install` | Manages `fleet.lock.json` / `components.lock.yaml` checksums and native package install previews. |
| `keel schedule list\|render\|next --config fleet.yaml` | Inspects 5-field cron schedules (`watch-resources`, `inspect-clean`, `trace-retention`, `backpass`, `fork-sync`, `ci-health`, `tool-update`, `state-backup`) and renders launchd/systemd units. |
| `keel tracing status --config fleet.yaml [--json]` | Audits tracing topology, exporter settings, and remote service probes. |
| `keel tracing canary --config fleet.yaml [--apply] [--json]` | Previews or sends one synthetic OTLP trace and reports the HTTP response and delivery counter delta. |
| `keel traces list\|show [--config fleet.yaml] [--limit N] [--project NAME] [--json]` | Queries MLflow 3.x/2.x trace stories with Basic Auth via env (`KEEL_MLFLOW_USERNAME`/`PASSWORD` or `MLFLOW_TRACKING_*`) and 240-char redacted previews. |
| `keel backup --config fleet.yaml [--dest dir] [--mlflow-db path] [--apply] [--json]` | Checks knowledge-base Git state and writes a timestamped SQLite online backup + `backup-latest.json`. |
| `keel projects [--workspace dir] [--json]` | Audits up to 64 top-level Git checkouts for context hubs, Foundations, and health scores. |
| `keel projects verify-deploy --url <url> --expect-text <text> [--expect-commit sha] [--json]` | Performs one bounded read-only HTTP 200 GET check on HTTPS or loopback URLs. |
| `keel front-door status --config fleet.yaml [--json]` | Reads relay liveness and aggregate SQLite outbox counts without reading message bodies. |
| `keel demo --dir ./keel-demo [--apply] [--json]` | Scaffolds an isolated sandbox Git repository with a seeded test failure for quick local practice. |

### Studio UI Server (`keel ui`)

`keel ui [--config fleet.yaml] [--bind 127.0.0.1:7420] [--once-json] [--read-only] [--shutdown-on-eof] [--allow-tailnet-actions] [--enable-voice]`

- **Security:** Binds to loopback by default, enforces a strict offline Content Security Policy (`default-src 'self'`), and issues a session cookie + CSRF token (`GET /api/auth/session` + `X-Keel-Token` + exact loopback `Origin`) on mutating routes.
- **Guarded Two-Step Mutations:** `GET /api/actions` lists the closed action registry (`tracing.canary`, `component.check_pins`, `fleet.sync`, `inspect.clean_preview`, `inspect.clean`, `backpass.dataset`, `project.evaluate`, `job.dispatch`). Clients call `POST /api/actions/plan` then `POST /api/actions/confirm` within 5 minutes; `GET /api/receipts` records immutable receipts.
- **Tailnet Access:** Use Tailscale Serve as an HTTPS proxy; remote mutations remain blocked unless `--allow-tailnet-actions` is set and `Authorization: Bearer $KEEL_TAILNET_TOKEN` (>=24 chars) is supplied.
- **Read-Only Routes:** `/api/health`, `/api/shell`, `/api/overview`, `/api/status`, `/api/inspect`, `/api/workers`, `/api/workers/activity`, `/api/sessions`, `/api/sessions/search`, `/api/sessions/<id>`, `/api/method`, `/api/quota`, `/api/tracing`, `/api/advise`, `/api/traces`, `/api/projects`, `/api/factories`, `/api/ci`, `/api/network`, `/api/accounts`, `/api/coordinators`, `/api/decisions`, `/api/loops`, `/api/slo`, `/api/control`, `/api/front-door`, `/api/jobs`, `/api/fleet-freshness`, `/api/events`.

---

## Manifest Schema & Verification

- **Schema:** [`schema/fleet-v2.json`](../schema/fleet-v2.json)
- **Full example:** [`examples/fleet-v2.example.yaml`](../examples/fleet-v2.example.yaml)
- **Profiles:** [`profiles/laptop.yaml`](../profiles/laptop.yaml), [`profiles/mac-mini-station.yaml`](../profiles/mac-mini-station.yaml), [`profiles/ubuntu-vps.yaml`](../profiles/ubuntu-vps.yaml), [`profiles/k8s-worker.yaml`](../profiles/k8s-worker.yaml)

Build & verify from source (requires Rust and Cargo 1.100+):

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

After changing any schema struct, regenerate [`schema/fleet-v2.json`](../schema/fleet-v2.json) with:

```sh
cargo run --locked -- schema --output schema/fleet-v2.json
```

---

## Local Documentation Index

- [Keel Adoption & Swap Guide](../ADOPTION.md) — Rung 1/2/3 onboarding and pluggable adapter recipes
- [Keel Checkout Guide](context.md) — source layout, boundaries, and verification entry points
- [Keel Studio Design Guide](design.md) — UI architecture, visual grammar, and 300 KiB bundle budget
- [Security Model](security-model.md) — probe bounds, redaction rules, and trust boundaries
- [Failure Modes](failure-modes.md) — diagnostic failure modes and recovery expectations
- [Fleet Comparison](fleet-compare.md) — offline target vs evidence verification
- [Method Impact](method-impact.md) and [Model Benchmark Example](model-benchmark-example.md) — paired experiment and scoring guides
- [Standalone Export Checklist](standalone-export.md) — release archive and Homebrew verification
- [Specifications Index](specs/README.md) — Specs 01–20 and implementation evidence
- Built-in agent skills: [`skills/keel-setup/SKILL.md`](../skills/keel-setup/SKILL.md), [`skills/keel-advisor/SKILL.md`](../skills/keel-advisor/SKILL.md)
