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
| `keel patch-loops [--project NAME] [--repo DIR] [--as-of TIME] [--json]` | Local read-only | Emit `keel.patch-loops.report.v1` with deterministic thrash/iteration classes, coverage honesty, and 7-day churn hotspots (Spec 52). `keel patch-loops replay --input FILE [--json]` replays labeled fixtures offline. |
| `keel inspect [--config fleet.yaml] [--full] [--clean [--dry-run \| --apply]] [--json]` | Local + SSH hosts | Managed worktree metadata, dead Codex project paths, allowlisted cache sizes, generation candidates, and macOS markers. `--clean --apply` executes allowlisted cleanup. `--clean` also reports live Git worktrees in the shared `keel cleanup` buckets. |
| `keel cleanup [--config fleet.yaml] [--host ID \| --all-hosts] [--tier observe \| safe] [--dry-run \| --apply] [--full \| --budget-ms MS] [--workspace-root DIR]... [--worktree-root DIR]... [--tmp-root DIR]... [--idle-days N] [--approve-build-outputs] [--approve-merged-worktrees] [--approve-unmerged-worktrees] [--approve-docker-volumes] [--approve-declared-caches] [--init-settings] [--json]` | Local or fleet hosts | Tiered host housekeeping (Spec 20). Tier 0 previews and reports `truncated` plus `elapsed_ms`. Tier 1 (`--tier safe --apply`) reclaims ecosystem caches, orphaned `keel-*` temp entries and container build cache. Approval flags remove idle build outputs (including task-local Gradle caches and project `.gradle`), merged or unmerged clean Git worktrees, dangling container volumes, and caches declared in `workspace.toml`. Every linked worktree needs an approval flag, wherever it lives. `--worktree-root` and `cleanup.worktree_roots` only add places to search. An output or declared cache that contains a repository is kept. A directory marked only by a `CACHEDIR.TAG` is listed for review. `--init-settings` previews that file. Worktree cleanup protects lease overlaps, ignored files and detached commits without a ref. It rechecks HEAD, approval class and activity before removal. Remote runs require Keel and forward limits, roots, idle days and approvals. Use `--budget-ms` on remote hosts. `--full` is local only. |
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
| `keel context snapshot --project ID [--json]` | Emit a content-addressed pin (`version`, `projectId`, `revision`, `snapshotId`) for the approved Context Hub revision offline (Spec 56). Does not write to a repository. |
| `keel context resolve --query FILE [--pin FILE] [--repo DIR] [--session ID] [--turn ID] [--harness NAME] [--observed-slice FILE] [--json]` | Resolve a canonical query against a pinned snapshot into deterministic slice bytes with an untrusted-data header and write a local owner-only receipt (Spec 56). |
| `keel context verify RECEIPT [--observed-slice FILE] [--json]` | Replay recorded receipt inputs against the approved revision and verify `sliceId` and `supplementId` (`match`, `mismatch`, or `not_reproducible`) (Spec 56). |
| `keel context diff RECEIPT RECEIPT [--json]` | Compare two receipts without reading documents, reporting the first different input (`contract`, `snapshot`, `query`, `ranking`, `determinism_fault`, or `none`) (Spec 56). |
| `keel context status [--project ID] [--json]` | Group recorded local sessions by pin, report pin splits and local-only freshness (`current`, `behind`, `unknown`), and mark remote machines `not_checked` (Spec 56). |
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
| `keel worktree lease\|list\|status\|conflicts\|import\|completions\|release\|prune` | Manages isolated Git worktree leases under `$HOME/.keel/worktrees/`. Mutations require `--apply`; `release` refuses dirty worktrees. `import --repo PATH` leases the repository's existing linked worktrees in place. It reads `git worktree list` and skips missing, locked, active, dirty or detached entries with a reason. |
| `keel dispatch <envelope.md> --config fleet.yaml [--apply] [--json]` | Verifies a verbatim task envelope and previews or records admitted worker dispatch. |
| `keel route --config fleet.yaml [--factory ID] [--workload standard\|heavy] [--floor 40] [--json]` | Selects a reachable host with a non-blocked governor and a signed-in account above the quota floor. |
| `keel pipeline presets` or `keel pipeline inspect MECHANISM` | Inspects declarative stage pipeline presets and typed gates. `MECHANISM` accepts a preset name, such as `standard` or `review-gate`, or an `ai_dlc.mechanism` value. The `project_verify` gate runs the factory's verify command, or detects one from repository files. It fails and asks for `verify_cmd` when it finds none or several. |
| `keel loop start\|list\|status\|feed\|tick\|pause\|resume\|run` | Manages durable milestone ledgers under `$HOME/.keel/milestones/<id>/` (`events.jsonl`, atomic `state.json`, `loop.lock`). Enforces quota floors, opposite-vendor review, locked globs, and a 3-strike breaker. Never advances `main`. |
| `keel jobs list\|logs <id>\|cancel <id> [--json]` | Inspects or cancels detached background jobs stored under `~/.keel/jobs/<id>/` (with automatic credential redaction on log reads). |
| `keel factory list\|doctor <id>\|status <id> --config fleet.yaml [--json]` | Audits project-scoped factories, `ai_dlc.mechanism` prerequisites (`keel-native`, `anthropic-harness`, `google-spec`, `aws-aidlc`, `custom`), verification commands, and recommended routes. |
| `keel accounts [--config fleet.yaml] [--json]` | Checks sign-in state and tracing/instruction markers across declared `agent_profiles` or discovered local `.claude-*` / `.codex` directories. |
| `keel coordinators [--config fleet.yaml] [--json]` | Audits instruction, session, account, and quota-floor hygiene for each host with a `coordinator_checkout`. See [Coordinator checkouts](#coordinator-checkouts). |
| `keel decisions [--config fleet.yaml] [--operator-evidence] [--json]` | Returns the unified severity-ranked attention queue (shared contract with Studio). |

---

### Session and quota adapters

Keel labels a worker's terminal session from exact executable names and known
environment variables. A session manager that Keel does not recognize can set
`KEEL_SESSION_KIND` (a lowercase name) and `KEEL_SESSION_ID` for its workers.

Provider quota uses native probes by default. To use `quota.probe_mode:
fallback_cli` or `cli_only`, set `KEEL_QUOTA_CMD` to one executable name or
path. Keel calls it with `--json --no-credential-refresh`, and adds
`--provider ID` to retry one provider. It must print `{"providers": [...]}`.
When the variable is unset, the `cli_only` report status is `not_configured`.

### Workspace roots

Project discovery, project actions and worker jobs share one list of workspace
roots. Keel uses the first source that applies:

1. An explicit `--workspace` flag, on commands that accept it.
2. `KEEL_WORKSPACE_ROOTS`: colon-separated absolute or `~/` paths.
3. Existing folders under the home directory: `workspace`, `code`, `projects`,
   `src`, `dev`, `repos`, `git` and `kits`. Keel uses `~/workspace` when none exists.

Worker jobs can only run inside a workspace root. Set the variable for the
Studio service as well as for your shell.

### Coordinator checkouts

Keel inspects a coordinator only when a host sets `coordinator_checkout`.
`KEEL_COORDINATOR_CHECKOUT` supplies the local host's path when the manifest
does not. Keel looks for common file names in that checkout. To choose other
files, add `.keel/coordinator.json` to it. Every key is optional and every path
is relative to the checkout:

```json
{
  "accounts_dir": "config/accounts",
  "quota_floor_file": "config/dispatch.json",
  "holds_file": "data/backlog.md",
  "process_markers": ["supervisor"]
}
```

`process_markers` lists extra words that identify the running coordinator
process. Claude and Codex processes are recognized without it.

### Worker roster freshness

`keel workers --json` and Studio's `/api/workers` report Unix seconds from
the collector clock. `as_of` marks completion of the worker scan, before
optional session discovery. `last_seen` maps each successful host ID to
that time, including hosts with zero workers. Studio can retain an earlier
time for a failed host. An absent entry means no successful observation.

If any probe fails, `partial` is true. `hosts_unavailable` still lists the
failed host IDs. `host_failures` maps those IDs to the following reasons.

| Reason | Evidence |
| --- | --- |
| `missing_python3` | The probe shell explicitly reported that it could not find `python3`. |
| `timeout` | The bounded probe exceeded its deadline. |
| `decode_error` | The decoder received more than 32 KiB or could not decode the JSON or samples. |
| `unreachable` | Output exceeded the 4 MiB process limit before decoding, or another transport, command or probe execution failure occurred. |

The CLI makes one scan. Studio sets `stale` to true when a refresh fails
and it shows a previous observation. The previous counts, `as_of` and
`last_seen` remain unchanged. A normal cache hit alone does not make data
stale. If any host responds, Studio shows only the current workers from
successful hosts. If no host responds on the first scan, the empty partial
roster does not establish that all machines are idle.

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
| `keel effectiveness report --events <events.json> [--candidate <cand.json>] [--gate <gate.json>] [--attention-enabled] [--json]` | Offline harness effectiveness report (Spec 49): verified outcomes, rework counts, preassigned difficulty, stratification, and per-experiment quality/cost gates (`>= 5` tasks per arm floor). Human attention tracking is off by default and never inferred; the headline rate is hidden when coverage is missing. |
| `keel effectiveness attention-summary --events <events.json> [--attention-enabled] [--json]` | Summarizes manual attention intervals (overlap-unioned per operator), separate estimates, and coverage gaps. |
| `keel effectiveness prune-attention --events <events.json> --before-epoch <SECS> [--json]` | Previews retention pruning of expired attention intervals without mutating the file. |
| `keel benchmark discover analyze --input <snapshot.json> [--advisor <proposal.json>] [--policy <policy.json>] [--json]` | Deterministic workflow benchmark discovery (Spec 50): zero AI required, sealed holdout partition by task family, honest abstention on partial coverage/thin support/confounders, stub advisor validation, and advisory-only comparison preview. |
| `keel benchmark discover split --input <snapshot.json> [--seed N] [--holdout-pct 25] [--retire-family ID]... [--json]` | Builds a versioned task-family dataset manifest and retires exposed holdout families. |
| `keel benchmark discover verify-checkpoint --checkpoint <cp.json> --owner <ID> --revision <REV> --split-digest <HEX> [--json]` | Refuses stale owner, revision mismatch, or altered split digests before resuming discovery. |
| `keel proposals propose\|status\|approve\|reject\|apply\|rollback --store <dir> --config <file>` | Hash-keyed offline change proposals (Spec 19) gated by a criterion (`regression` or `improvement`), spend cap, and single-use owner approval grant. |
| `keel rollback --store <dir> --config <file> --grant <grant.json> [--apply] [--json]` | Previews or restores the exact prior bytes from an applied proposal's grant receipt. |
| `keel report --share [--receipts-dir DIR] [--format markdown\|json\|svg] [--out FILE] [--json]` | Generate an anonymized aggregate card. The default format is Markdown. |
| `keel report --receipts-dir <dir> [--html-out path] [--json]` | Aggregates session, PR, task, governor, cleanup, and Retro receipts into a Factory Yield Card. |
| `keel context-hub validate <path> [--ref R] [--scope DIR] [--json]` | Validates a committed `context-hub.yaml` offline at a resolved commit (Spec 47). Exits non-zero when context health is `broken` or `unreachable`. |
| `keel context-hub preview <scope> [--json]` | Read-only discovery in one directory: tracked hubs, candidates, member pointers and legacy hints. No fetch, clone, indexing or writes. |
| `keel context-hub plan --hub P [--member URL]... [--role R]... [--scope DIR]` | Creates a single-use tracking plan for a hub and a selected member subset. `confirm <token>` approves it once; `cancel <token>` writes no grant. |
| `keel context-hub state\|link-checkout\|lifecycle\|resolve` | Shows grants, links an SSH-alias checkout, pauses/resumes/untracks/refreshes or reports access loss, and resolves one approved document with a receipt. |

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

### Daily Retro digest

Run `keel retro digest --date 2026-12-20 --json` for a UTC calendar day,
or `keel retro digest --window 24h --json` for the preceding 24 hours.
With neither option, the command uses the previous complete UTC day, including
scheduled runs. Explicit current or future dates are marked partial. Add `--config`
to include the configured authenticated MLflow reader and local hygiene.
The command calls no model. It replaces the same dated Markdown and JSON
files under `.keel/retro` in the home state directory on rerun.
Rolling windows use separate `-window-24h` files. JSON is the authoritative
record and is written last. Markdown is a derived view containing that JSON
and can be rebuilt from it after an interrupted write.

The report distinguishes unavailable sources, explicit bounded-read
truncation and verified empty trace inventories. Remote host coverage remains
unknown without per-host evidence. Hygiene is labelled “this host only”.
Harness inventory truncation is explicit at the 64-file per-harness cap or
4,096-entry walk budget. Undated records are counted separately as `undated`
and excluded from the dated totals without implying scan truncation.
The current frozen-finding ledger is included separately from dated traces.
Retro schedules invoke the absolute Keel executable with `retro digest`;
schedule rendering warns and skips kinds with no implemented provider.
Local units retain a stable symlinked install path when available. Remote
units use `/opt/homebrew/bin/keel` on macOS and `/usr/local/bin/keel` on Linux.
Install Keel at that target path before loading a remote unit.
Remote Retro units omit the controller's `--config` path and run in standalone
mode. Local units retain the explicit config path.

Use `keel validate --config fleet.yaml --json` to report unsupported providers
as warnings. Doctor and schedule rendering also report them. `schedule list`
labels these entries `unimplemented`, and `schedule next` excludes them from
due jobs while listing them under `skipped`. Ordinary fleet loading is quiet.

Retro schedules now always produce a digest. The former Setup Hub preview
mapping of `dry_run: false` to `ingest-traces --apply` is retired. Digest jobs
do not ingest findings or emit proposals. `target_repos` and
`emit_skill_proposals` are ignored by this schedule provider.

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
Call `tools/list` for the installed schemas. The registry has **25 tools** in three bands (**20 Read**, **2 Propose**, **3 Act**).
The server marks **21 tools read-only** (`readOnlyHint: true`). These include all
20 Read tools and the Act catalog. The other four tools can write state.

| Band | Tool | Operation |
| --- | --- | --- |
| Read | `keel_swap_workloads` | Inspect local Linux cgroup v2 swap charges and memory pressure, or select a configured host ID. |
| Read | `keel_status` | Report host hardware and tools. |
| Read | `keel_doctor` | Check prerequisites and fleet configuration. |
| Read | `keel_inspect` | Audit host hygiene without cleanup. |
| Read | `keel_governor_status` | Report local pressure and admission. |
| Read | `keel_advise` | Assemble review evidence. Set `local_only` to skip remote comparisons. |
| Read | `keel_decisions` | List open operator decisions and pressure evidence. |
| Read | `keel_housekeep` | Preview housekeeping candidates, coverage and proposal counts. |
| Read | `keel_workers` | List workers and lifecycle states. Filter by host, state, lifecycle or project. |
| Read | `keel_proposals` | Summarize benchmark proposals and experiment counts. |
| Read | `keel_patch_loops` | Report redacted Spec 52 patch-loop classifications and 7-day churn hotspots. |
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

#### Capability Matrix: MCP vs Studio vs CLI

MCP exposes **16 of 37** Studio action catalog entries through `keel_action_catalog`,
`keel_action_plan`, and `keel_action_apply`. The remaining **21** actions are
intentionally excluded from MCP and require loopback Studio or CLI access. No
new MCP tools are added for CLI-only inspection paths such as detailed network
or route checks.

**Catalogued MCP Actions (16)**

| Tier | Action IDs |
| --- | --- |
| `immediate` (4) | `component.check_pins`, `security.scan`, `fleet.sync_preview`, `inspect.clean_preview` |
| `preview` (8) | `tracing.canary`, `retro.pin_trace`, `catalog.init`, `fleet.init`, `setup.method_pack`, `security.watchdog`, `experiment.propose`, `mcp.proposal_decide` |
| `confirm` (4) | `housekeep.safe_reclaim`, `inspect.clean`, `fleet.sync`, `experiment.run` |

**Intentionally Excluded from MCP — Studio / Loopback-Only Actions (21)**

| Action ID | Reason excluded from MCP | CLI equivalent |
| --- | --- | --- |
| `tracing.auth_init` | Handles trace reader credentials | `keel tracing auth init` |
| `fleet.deploy_self` | Replaces installed binaries across hosts | `keel fleet deploy-self` |
| `fleet.deploy_self_release` | Deploys release binaries across hosts | `keel fleet deploy-self --release-url ...` |
| `host.onboard` | Modifies fleet manifest and SSH trust | `keel host add` / `keel host onboard` |
| `host.tune_resources` | Alters host resource admission ceilings | Edit `fleet.yaml` / Studio |
| `account.refresh_token` | Touches local provider auth/tokens | `keel accounts` |
| `account.guided_auth` | Interactive operator sign-in steps | `keel accounts` |
| `setup.tracing` | Rewrites fleet tracing topology | `keel tracing bootstrap` |
| `setup.schedules` | Rewrites declared fleet schedules | `keel schedule` |
| `setup.method_root` | Rewrites local method and skill roots | Edit `fleet.yaml` / Studio |
| `retro.run` | Runs trace ingestion and hygiene writes | `keel retro hygiene` / `keel retro ingest-traces` |
| `retro.dataset` | Exports local eval dataset files | `keel retro dataset` |
| `backpass.run` | Legacy alias for `retro.run` | `keel backpass ...` |
| `security.bootstrap` | Checks host sensor installation recipes | `keel security bootstrap` |
| `backpass.dataset` | Legacy alias for `retro.dataset` | `keel backpass dataset` |
| `project.evaluate` | Runs external agent audit process | Studio audit |
| `job.dispatch` | Starts arbitrary headless worker prompt | `keel dispatch` / `keel run` |
| `notifications.configure` | Changes outbound notification settings and webhook egress | Edit `fleet.yaml` / Studio |
| `notifications.test` | Sends an outbound test notification to configured channels | `keel notify test` |
| `benchmark.prepare` | Curates local historical tasks and stages private benchmark suites | `keel benchmark try` |
| `benchmark.run` | Runs paid model benchmark attempts across isolated checkouts | `keel benchmark try --apply` |

The notification actions retain their Spec 39 tiers in Studio:

| Action ID | Studio tier |
| --- | --- |
| `notifications.configure` | `confirm` |
| `notifications.test` | `preview` |

**CLI-Only Operations (no MCP tool, no Studio action)**

| Area | Commands |
| --- | --- |
| Detailed network & route inspection | `keel network`, `keel adapter preview-route` |
| Emergency stop controls | `keel stop` |
| Worktree leases & durable loops | `keel worktree`, `keel loop` |
| Detached job inspection & control | `keel jobs` |
| Governed local command execution | `keel run -- ...` |
| Host discovery & live SSH probing | `keel host discover`, `keel host probe` |
| Render, backup, upgrade, eject & export | `keel plan`, `keel apply`, `keel backup`, `keel upgrade`, `keel eject`, `keel export` |
| Knowledge-base management | `keel kb` |
| Live operator-evidence modes | `keel decisions --operator-evidence`, `keel advise --operator-evidence`, `keel inspect --full` |

Both proposal tools share a limit of 128 pending reviews. Approved and
dismissed records do not count. At capacity, Keel accepts retries of pending
proposals and refuses new submissions until a reviewer resolves one.

If Keel cannot list the queue, Decisions shows a warning and
`keel_health_summary` returns `null` for `open_decisions.mcp_pending`.
If an older queue exceeds the limit, a reviewer can still plan and confirm
`mcp.proposal_decide` with a known proposal ID.

### Fleet Rendering, Sync, Tracing & Backups

| Command | Behavior |
| --- | --- |
| `keel plan --config fleet.yaml [--state-dir .keel] [--json]` | Previews rendered host policies, tracing env/unit files, and harness snippets. |
| `keel apply --config fleet.yaml --state-dir <dir> [--dry-run \| --apply] [--json]` | Atomically writes rendered artifacts with `.bak` backups and `receipts/apply-latest.json` (64-bit FNV-1a `config_digest`). |
| `keel fleet sync --config fleet.yaml [--include-profiles] [--dry-run \| --apply] [--json]` | Previews or reconciles profile directories, macOS Spotlight markers, method rule projections, and tool drift hints across SSH hosts. Declared profiles receive the method kit only with `sync_method: true`. Add `--include-profiles` for [portable preferences and additive assets](specs/38-harness-profile-sync-and-mcp-plan.md). |
| `keel fleet compare --target <file> --evidence <file> [--json]` | Offline comparison of target revisions against exported host evidence ([fleet compare guide](fleet-compare.md)). |
| `keel fleet deploy-self [--config fleet.yaml] [--host ID] [--binary PATH] [--release-url URL] [--sha256 HASH] [--signature SIGNERS] [--from-source [--source-repo PATH]] [--dry-run \| --apply] [--json]` | Preview verified binary deployment over SSH. Remote source builds require `--from-source` and a checkout path on the target host, from `--source-repo` or `KEEL_DEPLOY_SOURCE`. The checkout can be the Keel crate or a repository with it in `keel/`. |
| `keel upgrade <component> --config FILE --ref SHA [--lock FILE] [--apply] [--json]` | Check the ordered fleet upgrade before applying it. The component declares its steps under `upgrade` in `components.lock.yaml` beside the config ([example](../examples/components.lock.example.yaml)). |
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
| `keel projects [--workspace dir] [--json]` | Audits up to 64 top-level Git checkouts across the [workspace roots](#workspace-roots) for repository basics (docs, tests, CI or a build manifest, `.gitignore`), broken doc links and context hubs. Scores use the basics and links only. Linked worktrees are listed with `is_linked_worktree: true` and are not counted as projects. `exclude_projects` in `~/.config/keel/workspace.toml` hides named checkouts. |
| `keel projects verify-deploy --url <url> --expect-text <text> [--expect-commit sha] [--json]` | Performs one bounded read-only HTTP 200 GET check on HTTPS or loopback URLs. |
| `keel front-door status --config fleet.yaml [--json]` | Reads relay liveness and aggregate SQLite outbox counts without reading message bodies. The relay is live when the PID in its `status.json` is running and started before the file was written. `KEEL_FRONT_DOOR_STATE_DIR` and `KEEL_FRONT_DOOR_STATUS_FILE` override the paths. `KEEL_FRONT_DOOR_HEALTH_URL` checks a loopback HTTP endpoint instead. |
| `keel demo --dir ./keel-demo [--apply] [--json]` | Scaffolds an isolated sandbox Git repository with a seeded test failure for quick local practice. |

### Verify an MLflow spoke

`Spoke → collector → MLflow experiment → authenticated trace reader`

Only a fresh match in the experiment confirms delivery.

1. Preview with `keel tracing canary --config fleet.yaml --json`. The
   preview shows the source host and trace ID. It sends nothing.
2. Add `--apply` to generate and send a new test trace. Check `canary.state`.
   A successful POST alone gives `sent`. Only `observed` confirms delivery.
3. If delivery is unconfirmed, check `keel tracing auth status --config fleet.yaml`.
   Run `keel tracing status --config fleet.yaml --json` on the same spoke
   or refresh Studio's Run timeline to check again without resending.

| State | Evidence |
|---|---|
| `configured` | Preview, no recorded attempt, or no successful POST. |
| `sent` | The collector returned HTTP 2xx. Delivery remains unconfirmed. |
| `observed` | The experiment returned this trace ID with status `OK` and a timestamp at or after the send time. |

Apply saves the latest attempt under `~/.keel/canary-<scope>.json` for
the source host and tracing configuration. A failed POST returns a nonzero
exit code. Check `canary.unconfirmed` for a failed send or missing readback.
The CLI and Studio use authenticated `GET /api/2.0/mlflow/traces/{request_id}/info`.
They try `tr-{id}` first and retry once with the bare ID only after HTTP 404.
Only `trace_info.status` of `OK` confirms a matching trace. An `ERROR`,
`IN_PROGRESS`, unknown or missing status leaves the attempt at `sent`.
Newer traffic and project filters do not affect this check.
If the current read cannot confirm delivery, check `canary.reason`.

| Reason | Next step |
|---|---|
| `send_failed` | Check collector access before sending again. |
| `not_configured` | Configure the MLflow hub endpoint and experiment. |
| `hub_unavailable` | Check the hub URL and service availability. |
| `auth_required` | Check reader credentials and experiment permissions. |
| `not_found_yet` | Check again after the collector flushes. Verify the experiment, send time and trace status. |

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
