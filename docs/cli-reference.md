# Keel CLI, Config & API Reference

Deep reference for the `keel` binary, `fleet.yaml` (`schema_version: "2"`), guarded Studio HTTP routes, and local specification documents. For installation and progressive adoption, see [ADOPTION.md](../ADOPTION.md).

Use `keel help-all` for the full catalog. `keel --help` lists the first nine commands in the default build. Use `keel <command> --help` for individual options.

| Primary command | Aliases |
| --- | --- |
| `keel retro` | `keel backpass`, `keel skill-review` |
| `keel cleanup` | `keel housekeep` |
| `keel apply` | `keel reconcile` |
| `keel front-door` | `keel inbox` |
| `keel loop start` | `keel loop init` |
| `keel proposals propose` | `keel proposals plan` |
| `keel stop --clear` | `keel stop --resume` |

## Core Diagnostics, Admission & Housekeeping

Run `keel` to see local readiness and the active config path. Commands such as `status`, `run` and `ui` prefer an explicit `--config`, then a trusted user file under `$XDG_CONFIG_HOME/keel` or `~/.config/keel`. Keep raw probe output private because it can include hostnames and workspace paths. See the [security model](security-model.md) for input and probe bounds.

| Command | Scope | Behavior & Output |
| --- | --- | --- |
| `keel status [--config fleet.yaml] [--json]` | Local host + declared SSH hosts | OS, architecture, hostname, RAM, swap, free disk headroom, and tool versions. |
| `keel doctor [--config fleet.yaml] [--lock components.lock.yaml] [--json]` | Local host + optional manifest/lock | Pass, warning, or failure checks with repair hints inside a 5-second budget. Exits nonzero on failure. |
| `keel governor status [--config fleet.yaml] [--json]` | Local host | Admission state (`GREEN`, `YELLOW`, `RED`), reasons, cold-swap vs active-pressure calibration, `soft_yellow_eligible`, worker idle timeout, and `allow_background_spawns`. |
| `keel inspect [--config fleet.yaml] [--full] [--clean [--dry-run \| --apply]] [--json]` | Local + SSH hosts | Managed worktree metadata, dead Codex project paths, allowlisted cache sizes, generation candidates, and macOS markers. `--clean --apply` executes allowlisted cleanup. |
| `keel cleanup [--config fleet.yaml] [--host ID \| --all-hosts] [--tier observe \| safe] [--dry-run \| --apply] [--json]` | Local or fleet hosts | Tiered bounded host housekeeping (Spec 20): Tier 0 observe, Tier 1 safe auto-reclaim of allowlisted caches/stale leases (`--tier safe --apply`), Tier 2 proposals for large DBs or dirty worktrees. |
| `keel run [--config fleet.yaml] [--allow-yellow] [--override-governor] [--name NAME] [--json] -- COMMAND ...` | Local host | Checks stops and capacity before launch. A governor override still respects stops. |
| `keel ci status --config fleet.yaml [--json]` | Configured repositories | Shows CI allowance and recent runs. |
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
| `keel init [--write] [--profile laptop\|station\|worker] [--json]` | Previews a laptop config by default. `--write` creates the trusted user config once and prints a JSON receipt. |
| `keel init [--profile laptop\|station\|worker] --output fleet.yaml [--apply] [--force] [--json]` | Generates a calibrated `fleet-v2` manifest. Assigns Rung 1/2/3, sets default worker limits (2 up to 18 GiB RAM, 3 above 18 GiB, 4 from 32 GiB), reserves 25% of free disk (5–20 GiB), and enables macOS Spotlight exclusions. |
| `keel onboard [--profile ...] [--tracing-host ...] [--kb-dir kb] [--output fleet.yaml] [--dry-run \| --apply] [--json]` | Day-0 setup with optional tracing topology and knowledge-base scaffold. `keel onboard init --rung 1 --workspace .` scans local repos and tools. |
| `keel host list [--config fleet.yaml] [--json]` | Lists host IDs, profiles, connection kinds, capabilities, and primary roles. |
| `keel host discover [--config fleet.yaml] [--json]` | Lists Tailscale peers and direct SSH aliases. Preview a candidate with `keel host add TARGET`. |
| `keel host probe [--config fleet.yaml] [--host ID] [--json]` | Probes one or all declared SSH hosts (host-key updates, shared sockets, and forwarding disabled). Exits nonzero if any probe fails. |
| `keel host add --config fleet.yaml --id ID --profile PROFILE --ssh HOST [--capability CAP...] [--apply] [--json]` | Validates and previews a new host entry. `--apply` writes `fleet.yaml` and saves `fleet.yaml.bak`. |
| `keel host onboard --id ID --profile PROFILE --user USER --host HOST [--config FILE] [--dry-run \| --apply] [--json]` | Preview SSH and manifest setup for an unprivileged worker. |
| `keel adapter list\|check\|render --config fleet.yaml [--json]` | Inspects all six adapter slots (`glass`, `knowledge`, `front_door`, `voice`, `secrets`, `previews`), verifies local prerequisites, and flags policy violations. |
| `keel adapter preview-route --config fleet.yaml --branch BRANCH --port PORT [--json]` | Prints a `tailnet-only` `tailscale serve` preview command for ports 1024–65535 with safe branch validation. |
| `keel catalog init --repo DIR [--system NAME] [--lifecycle NAME] [--dry-run \| --apply] [--json]` | Preview a repository catalog descriptor. Use `--estate-destination PATH` to select an override. |
| `keel catalog audit --config fleet.yaml [--json]` | Check catalog descriptors for configured repositories. |
| `keel context audit [--repo DIR] [--json]` | Check the local decision index and records. Exit 2 indicates gaps. |
| `keel schema [--output path]` | Prints or writes the canonical `fleet-v2` JSON Schema ([`schema/fleet-v2.json`](../schema/fleet-v2.json)). |
| `keel export --config fleet.yaml --public [--output path] [--json]` | Strips private hostnames, identities, and paths to emit a reusable `stack_version: 1` recipe. |
| `keel eject [--config fleet.yaml] [--apply] [--json]` | Previews or unregisters Keel-owned local launchd/systemd units and direct `keel hook` entries while preserving repos, Git history, skills, and knowledge records. |
| `keel completions <bash\|zsh\|fish>` | Prints shell completion scripts. |

---

## Workers, Sessions, Dispatch & Durable Loops

| Command | Behavior |
| --- | --- |
| `keel workers [--config fleet.yaml] [--host ID] [--json]` | Samples local or SSH processes (4s timeout, up to 32 workers per host) without requiring a fleet file locally. |
| `keel workers backends [--config FILE] [--json]` | Detect local or configured session backends. |
| `keel workers reap [--config FILE] [--dry-run \| --apply] [--json]` | Preview or reclaim expired local leases. |
| `keel workers handback --milestone ID --worker-id ID --reason TEXT [--continuation TEXT] [--force] [--apply] [--json]` | Return control to the worker. Use `--force` for interrupted handback recovery. |
| `keel sessions list\|search\|read [--json]` | Scans up to 64 recent local transcripts per verified harness (Codex CLI, Claude Code, Antigravity), redacting credential patterns. `search` takes a query; `read <id> --from N --to M --max-bytes B` paginates turns. |
| `keel worktree lease\|list\|status\|conflicts\|migrate-treehouse\|completions\|release\|prune` | Manages isolated Git worktree leases under `$HOME/.keel/worktrees/`. Mutations require `--apply`; `release` refuses dirty worktrees. |
| `keel dispatch <envelope.md> --config fleet.yaml [--apply] [--json]` | Verifies a verbatim task envelope and previews or records admitted worker dispatch. |
| `keel route --config fleet.yaml [--factory ID] [--workload standard\|heavy] [--floor 40] [--json]` | Selects a reachable host with a non-blocked governor and a signed-in account above the quota floor. |
| `keel pipeline presets` or `keel pipeline inspect MECHANISM` | Inspects declarative stage pipeline presets and typed gates. |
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
| `keel method [--config fleet.yaml] [--json]` | Inspects installed harness instructions, rules, hooks, and skill telemetry, including remote samples and coverage limits. |
| `keel method sync --source <dir> [--harness all\|claude\|codex] [--target-dir <dir>] [--apply] [--json]` | Previews or applies managed instruction blocks (`AGENTS.md`, `CLAUDE.md` + `rules/`, `~/.gemini/GEMINI.md`) while preserving text outside managed markers. |
| `keel method telemetry --local [--json]` | Exports bounded per-host skill activation counts and timestamps. |
| `keel kb query <q> --kb-dir <dir> [--repo NAME] [--max-tokens 1024]` | Runs local BM25 search over `git-markdown-fts` records (`DEC-YYYY-NNN`, `LES-YYYY-NNN`), capped at 64 KiB per note. |
| `keel kb propose\|approve\|curate --kb-dir <dir>` | Queues (`proposal-first` / `auto-staged`), approves (`--apply`), and audits (`--stale-days 90`) Markdown knowledge records with secret scanning before publication. |
| `keel advise [--config fleet.yaml] [--local-only] [--operator-evidence] [--json]` | Assembles a bounded packet combining host health, drift, skill hygiene, and knowledge proposals without modifying files or calling an LLM. |
| `keel experiment plan --case <case.json> [--json]` | Plans a randomized (`off`/`on`), cost-bounded paired experiment for one optional component without launching workers. |
| `keel benchmark plan --suite <suite.json> [--json]` | Previews paired baseline vs challenger model/harness comparisons and spend ceilings. |
| `keel benchmark score --suite <suite.json> --results <results.json> [--json]` | Compares supplied attempt receipts against a recomputed plan (pass rate, median wall time, spend per accepted result, rework). |
| `keel experiment run --case FILE` or `keel benchmark run --suite FILE` | Preview isolated paired attempts. Both accept `[--out FILE] [--score-out FILE] [--dry-run \| --apply] [--json]`. Only `--apply` starts workers. |
| `keel proposals propose\|status\|approve\|reject\|apply\|rollback --store <dir> --config <file>` | Hash-keyed offline change proposals (Spec 19) gated by a criterion (`regression` or `improvement`), spend cap, and single-use owner approval grant. |
| `keel rollback --store <dir> --config <file> --grant <grant.json> [--apply] [--json]` | Previews or restores the exact prior bytes from an applied proposal's grant receipt. |
| `keel report --share [--receipts-dir DIR] [--format markdown\|json\|svg] [--out FILE] [--json]` | Generate an anonymized aggregate card. The default format is Markdown. |
| `keel report --receipts-dir <dir> [--html-out path] [--json]` | Aggregates session, PR, task, governor, cleanup, and Retro receipts into a Factory Yield Card. |

---

## Retro

Use `keel retro` to review frozen findings or analyze a set of session receipts.
Each command accepts `--json`. Put it after the subcommand.

| Command | Behavior |
| --- | --- |
| `keel retro` or `keel retro eval` | Return JSON counts by category, verified fixes, open findings and pass rate. |
| `keel retro --traces FILE [--skills-dir DIR] [--dead-days 30]` | Analyze sanitized JSON Lines receipts for friction, drift and repeated notes. Supply the installed skills directory to check inactivity relative to the newest receipt. |
| `keel retro hygiene --config FILE [--method-root DIR] [--cohort FILE]` | Review instruction size and skill hygiene. A cohort adds receipt evidence. This command only suggests changes. |
| `keel retro ingest-traces --config FILE [--project NAME] [--limit 20] [--dry-run \| --apply]` | Preview new findings for loops, at least two retries or an error. Apply appends deduplicated findings to `~/.keel/frozen-findings.jsonl`. |
| `keel retro ratchet` | Return JSON proposals ranked by guard type. No proposal runs automatically. |
| `keel retro dataset [--input PATH] [--harness NAME] [--holdout 0.15] [--min-turns 2]` | Preview training and holdout examples from local sessions or supplied input. Choose `claude`, `codex`, `antigravity`, `cursor` or `kiro`. The holdout fraction ranges from 0 to 0.5. The minimum turn count must be positive. |
| `keel retro dataset --frozen-findings [--expected-sha256 HASH]` | Export only minimized evaluation cases as `eval.jsonl`. The optional digest rejects changes since preview. This mode excludes input, harness, holdout and turn options. |

Both dataset modes accept `--dry-run` (default) or `--apply --out-dir DIR`.
The session export writes `train.jsonl`, `holdout.jsonl` and `post-train.manifest.json`.
The frozen export reads both ledgers under `~/.keel/` and `~/.keel/evals/`, even when empty.

## Security

`keel security` requires a subcommand. All four accept `--json`.
The scan and sensor checks run locally.

| Command | Behavior |
| --- | --- |
| `keel security scan [--config FILE]` | Check shareable artifacts, Keel state and harness MCP definitions. JSON includes `posture` counts and redacted findings with remediation steps. |
| `keel security sensors` | List `osquery`, `mcp-scan`, `falco`, `lulu` and `lynis` with installation and prerequisite status. No sensor runs. |
| `keel security bootstrap --sensor ID [--dry-run \| --apply]` | Preview prerequisites. Apply rechecks them and returns a receipt if they are met. Neither mode installs software. |
| `keel security watchdog (--enable \| --disable) [--interval SECONDS] [--dry-run \| --apply]` | Preview a user schedule for the next login. Apply writes a macOS `launchd` agent or Linux `systemd --user` units. Disable moves owned files to `.disabled`. The interval defaults to 900 seconds and accepts 300 through 86400. |

## Fleet Operations, Hooks, Tracing, MCP & Studio UI

### Hooks and replay

- **Hook gate:** `keel hook pre-tool|post-tool|stop [--ring-buffer path.jsonl]` reads up to 256 KiB JSON on stdin (e.g., `{"tool_name":"Bash","tool_input":{"command":"git status"}}`), enforces command policy without shell expansion, and exits `0` (allow) or `2` (block). Optional `--ring-buffer` records up to 200 redacted events (4 MiB max).
- **Hook replay:** `keel replay hooks --fixture <path.jsonl> [--json]` replays up to 4 MiB of recorded hook events against current policy.

### Model Context Protocol (MCP)

`keel mcp [--config fleet.yaml]` serves newline-delimited JSON-RPC on standard input and output.
Call `tools/list` for the installed schemas. The registry has **23 tools** in three bands.
The server marks **19 tools read-only** (`readOnlyHint: true`). These include all
18 Read tools and the Act catalog. The other four tools can write state.

| Band | Tool | Operation |
| --- | --- | --- |
| Read | `keel_status` | Report host hardware and tools. |
| Read | `keel_doctor` | Check prerequisites and fleet configuration. |
| Read | `keel_inspect` | Audit host hygiene without cleanup. |
| Read | `keel_governor_status` | Report local pressure and admission. |
| Read | `keel_advise` | Assemble review evidence. Set `local_only` to skip remote comparisons. |
| Read | `keel_decisions` | List open operator decisions and pressure evidence. |
| Read | `keel_housekeep` | Preview housekeeping candidates, coverage and proposal counts. |
| Read | `keel_workers` | List workers and lifecycle states. Filter by host, state, lifecycle or project. |
| Read | `keel_proposals` | Summarize benchmark proposals and experiment counts. |
| Read | `keel_sessions_list` | List recent local harness sessions. |
| Read | `keel_sessions_search` | Search session turns by `query`. |
| Read | `keel_sessions_read` | Read redacted turns by `session_id` with optional `from`, `to` and `max_bytes` bounds. |
| Read | `keel_fleet_sync_plan` | Preview redacted fleet changes. Profiles are included unless `include_profiles` is false. |
| Read | `keel_projects` | Summarize project catalog, health and delivery state. |
| Read | `keel_skills` | Show skill activity, health and coverage. |
| Read | `keel_traces_list` | List redacted traces with a bounded result count. |
| Read | `keel_traces_show` | Inspect a redacted trace by `id`. |
| Read | `keel_health_summary` | Combine readiness, controls, decisions, security and instruction drift. |
| Propose | `keel_propose_decision` | Queue a decision with `category`, `title` and `summary` for human review. |
| Propose | `keel_propose_method_update` | Queue a method change with `kind`, `target` and `rationale`. Neither proposal tool applies changes. |
| Act | `keel_action_catalog` | List allowed actions and tiers. This lookup is read-only. |
| Act | `keel_action_plan` | Preview `action_id` with optional `params`. Save a single-use grant for five minutes and return the plan ID and digest. |
| Act | `keel_action_apply` | Supply `plan_id` and `apply`. False previews without execution. True checks the grant, control flags and tier-specific readiness before execution. An optional `confirm_digest` must match. |

### Fleet Rendering, Sync, Tracing & Backups

| Command | Behavior |
| --- | --- |
| `keel plan --config fleet.yaml [--state-dir .keel] [--json]` | Previews rendered host policies, tracing env/unit files, and harness snippets. |
| `keel apply --config fleet.yaml --state-dir <dir> [--dry-run \| --apply] [--json]` | Atomically writes rendered artifacts with `.bak` backups and `receipts/apply-latest.json` (64-bit FNV-1a `config_digest`). |
| `keel fleet sync --config fleet.yaml [--include-profiles] [--dry-run \| --apply] [--json]` | Previews or reconciles profile directories, macOS Spotlight markers, method rule projections, and tool drift hints across SSH hosts. Add `--include-profiles` for [portable preferences and additive assets](specs/38-harness-profile-sync-and-mcp-plan.md). |
| `keel fleet compare --target <file> --evidence <file> [--json]` | Offline comparison of target revisions against exported host evidence ([fleet compare guide](fleet-compare.md)). |
| `keel fleet deploy-self [--config fleet.yaml] [--host ID] [--binary PATH] [--release-url URL] [--sha256 HASH] [--signature SIGNERS] [--from-source] [--dry-run \| --apply] [--json]` | Preview verified binary deployment over SSH. Remote source builds require `--from-source`. |
| `keel upgrade firstmate\|omnigent --config FILE --ref SHA [--apply] [--json]` | Check the ordered fleet upgrade before applying it. |
| `keel component list\|verify\|check-pins\|sync\|install` | Manages `fleet.lock.json` / `components.lock.yaml` checksums and native package install previews. |
| `keel schedule list\|render\|next --config fleet.yaml` | Inspects 5-field cron schedules (`watch-resources`, `inspect-clean`, `trace-retention`, `backpass`, `fork-sync`, `ci-health`, `tool-update`, `state-backup`) and renders launchd/systemd units. |
| `keel tracing backends [--json]` | List trace stores and prerequisites. |
| `keel tracing bootstrap --backend ID [--host ID] [--config FILE] [--endpoint URL] [--export-from ID] [--dry-run \| --apply] [--json]` | Preview tracing setup. Apply writes the specified fleet manifest. |
| `keel tracing hub --config FILE [--dry-run \| --apply] [--json]` | Preview a loopback trace receiver. Apply starts it. |
| `keel tracing auth status\|init --config FILE [--json]` | Check or initialize MLflow reader credentials. |
| `keel tracing hook antigravity` | Emit a redacted span from a lifecycle event on standard input. |
| `keel tracing status --config fleet.yaml [--json]` | Audits tracing topology, exporter settings, and remote service probes. |
| `keel tracing canary --config fleet.yaml [--apply] [--json]` | Previews or sends one synthetic OTLP trace and reports the HTTP response and delivery counter delta. |
| `keel traces list [--config FILE] [--limit 20] [--project NAME] [--json]` | List trace summaries and analytics from the selected backend. |
| `keel traces show TRACE_ID [--config FILE] [--json]` | Inspect a trace story. |
| `keel backup --config fleet.yaml [--dest dir] [--mlflow-db path] [--apply] [--json]` | Checks knowledge-base Git state and writes a timestamped SQLite online backup + `backup-latest.json`. |
| `keel projects [--workspace dir] [--json]` | Audits up to 64 top-level Git checkouts for context hubs, Foundations, and health scores. |
| `keel projects verify-deploy --url <url> --expect-text <text> [--expect-commit sha] [--json]` | Performs one bounded read-only HTTP 200 GET check on HTTPS or loopback URLs. |
| `keel front-door status --config fleet.yaml [--json]` | Reads relay liveness and aggregate SQLite outbox counts without reading message bodies. |
| `keel demo --dir ./keel-demo [--apply] [--json]` | Scaffolds an isolated sandbox Git repository with a seeded test failure for quick local practice. |

### Studio UI Server (`keel ui`)

`keel ui [--demo] [--config fleet.yaml] [--bind 127.0.0.1:7420] [--once-json] [--read-only] [--shutdown-on-eof] [--allow-tailnet-actions] [--enable-voice]`

- **Security:** Binds to loopback by default, enforces a strict offline Content Security Policy (`default-src 'self'`), and issues a session cookie + CSRF token (`GET /api/auth/session` + `X-Keel-Token` + exact loopback `Origin`) on mutating routes.
- **Guarded Two-Step Mutations:** `GET /api/actions` lists the available actions and tiers, including `retro.pin_trace`, `retro.dataset`, `security.scan` and `security.watchdog`. Clients call `POST /api/actions/plan` then `POST /api/actions/confirm` within 5 minutes. Read receipts with `GET /api/receipts`.
- **Tailnet Access:** Use Tailscale Serve as an HTTPS proxy; remote mutations remain blocked unless `--allow-tailnet-actions` is set and `Authorization: Bearer $KEEL_TAILNET_TOKEN` (>=24 chars) is supplied.
- **Read-Only Routes:** `/api/health`, `/api/doctor`, `/api/retro`, `/api/security`, `/api/shell`, `/api/overview`, `/api/status`, `/api/inspect`, `/api/workers`, `/api/workers/activity`, `/api/sessions`, `/api/sessions/search`, `/api/sessions/<id>`, `/api/method`, `/api/quota`, `/api/tracing`, `/api/advise`, `/api/traces`, `/api/projects`, `/api/factories`, `/api/ci`, `/api/network`, `/api/accounts`, `/api/coordinators`, `/api/decisions`, `/api/loops`, `/api/slo`, `/api/control`, `/api/front-door`, `/api/jobs`, `/api/fleet-freshness`, `/api/events`.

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
- [Specifications Index](specs/README.md) — Specs 01–42 and implementation evidence
- Built-in agent skills: [`skills/keel-setup/SKILL.md`](../skills/keel-setup/SKILL.md), [`skills/keel-advisor/SKILL.md`](../skills/keel-advisor/SKILL.md)
