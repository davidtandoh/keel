# Keel

> **Stop your agent fleet from overloading your machines.** Keel checks whether a host has headroom before new AI coding agents start, shows live workers, and lets you take over a session from Studio.

`v0.1.1` · `MIT License` · `macOS & Linux (arm64 / x86_64)` · `Zero Node runtime`

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/overview-dark.png">
  <img alt="Keel Studio Overview showing host admission, live workers, and control summary" src="docs/assets/overview-light.png">
</picture>

## What Keel does

- **Watch** workers on this machine or over SSH and search their transcripts (`keel workers`, `keel sessions`).
- **Control** where new work starts based on available memory, disk space and provider quotas (`keel governor`, `keel route`, `keel stop`).
- **Recover** a stuck run by taking over its terminal and handing it back to the agent (`keel ui`).
- **Free space** by reviewing cleanup candidates before removing eligible caches, stale leases or unused worktrees (`keel housekeep`).
- **Compare** models, coding tools and methods on the same task using recorded outcomes, time and token use (`keel experiment`, `keel benchmark`).
- **Review** proposed changes to prompts, skills and configuration before approving them (`keel proposals`, `keel rollback`).

---

## Quick Start

Install the `v0.1.1` release (or [build from source](#build-and-run)):

```sh
# Homebrew (macOS and Linux)
formula=davidtandoh/tap/keel
brew install "$formula" && brew test "$formula"
```

```sh
# Alternatively, install to ~/.local/bin
repo=davidtandoh/keel
curl -fsSL "https://raw.githubusercontent.com/$repo/v0.1.1/packaging/install.sh" | sh -s -- --repo "$repo" --version v0.1.1
```

Create a single-host manifest, check machine readiness, and open Studio at `http://127.0.0.1:7420`:

```sh
mkdir -p ~/.config/keel
keel init --profile laptop --output ~/.config/keel/fleet.yaml --apply
keel governor status --json
keel ui --config ~/.config/keel/fleet.yaml
```

No manifest yet? Run `keel ui` standalone for local diagnostics, or `keel demo --dir ./keel-demo --apply` for an isolated sandbox repository.

---

## How it works

1. **Watch.** Keel reads local and remote host metrics. Studio shows workers, memory pressure and free disk space.
2. **Admit work.** Before a launch, the governor checks host limits. Green allows work, yellow limits it and red holds it. Routing also checks provider quotas and stop flags.
3. **Compare results.** Use `keel experiment plan` to plan paired runs. Use `keel benchmark score` to compare recorded outcomes, time and resource use.
4. **Review changes.** Inspect suggested changes with `keel proposals`. Preview host cleanup separately with `keel housekeep --dry-run`.

---

## Workflow Pack Pilot v0.1 (keel-pack + Codex, N=1)

**Pilot v0.1 (N=1; evaluates `keel-pack` + Codex, not Keel's admission governor; replication required: N>=5 across >=2 task families)**

One pair of Codex runs tackled the same task in isolated worktrees at the same commit. The task was to keep a large cache from exhausting the housekeeping scan budget before other categories could be checked. The baseline ran first. Both patches passed the acceptance checks.

| Metric | Arm A — Baseline | Arm B — Method-Guided | B vs A |
| --- | ---: | ---: | ---: |
| Outcome | accepted | accepted | 0 regressions |
| Wall time | 625.8s | 435.8s | -30.4% |
| Shell commands | 107 | 70 | -34.6% |
| Input tokens (including cached) | 6.84M | 3.48M | -49.1% |
| Output tokens | 17.0k | 13.4k | -21.4% |
| Blind review | 15/20 | 18/20 | +3 points |

The scorecard found no predeclared regression in this pair. Two other planned pairs had no results. Subscription pricing left dollar costs unknown. This single task cannot establish a general advantage.

![Keel Studio Method view with experiment results and change proposals](docs/assets/method-light.png)

See the [benchmark scoring example](docs/model-benchmark-example.md) and [method impact guide](docs/method-impact.md) to plan your own comparison.

---

## Start Small, Add Optional Layers

- **Level 1 — One laptop.** Run Studio and inspect local workers with one binary. No remote host, database or daemon is required.
- **Level 2 — One workstation and an optional laptop.** Connect a workstation over SSH, choose a worker UI adapter and optionally collect traces.
- **Level 3 — Larger fleets.** Add Linux workers or more workstations. Use the same adapter settings to choose how to view and control workers.

---

## Pluggable Adapter Slots

The worker interface (`glass`) starts at `terminal`. The pane manager (`session_backend`) starts at `auto`. You can choose `herdr` for either or both. For example, Herdr can provide the interface while `tmux` manages panes. Changing one slot leaves the other unchanged.

| Slot | Supported Choices | Safety Invariant |
| --- | --- | --- |
| `glass` | `terminal` (default), `t3code`, `herdr`, `omnigent` | Preserves fleet state, governor budgets, and tool permissions |
| `session_backend` | `auto` (default), `herdr`, `tmux`, `rex`, `none` | Watch starts read-only. Input requires a lease. |
| `knowledge` | `git-markdown-fts` (default), `obsidian-vault`, `hybrid-vector`, `external-mcp` | Read-only index access with `proposal-first` writes by default |
| `front_door` | `grok-bot` (opt-in, `enabled: false` default) | Read-only diagnostics and inbox access, with no shell or privileged actions |
| `tracing` | `mlflow` (default), `otlp` (`loopback` or `tailnet-only`) | Optional, with limits on local storage and export time |

To switch from `terminal` to T3 Code, configure a workstation (`Level 2` or `Level 3`, `rung: 2` in `fleet.yaml`). The same applies to Herdr and Omnigent as worker UIs. Save this complete example as a separate `fleet.yaml` to test it alongside the Quick Start laptop configuration.

```yaml
schema_version: "2"
rung: 2
hosts:
  local:
    profile: station
    connection: {kind: local}
    capabilities: [core]
glass:
  adapter: t3code
session_backend:
  default: auto
```

Run `keel adapter check --config fleet.yaml --json`. Look for `ready` in the `glass` entry. If it reports `unavailable`, check that `t3 --version` works. See the [adapter guide](ADOPTION.md) for the other choices.

---

## Verified Coding Agents

[Register read-only Model Context Protocol (MCP) tools for your harness](ADOPTION.md#register-read-only-keel-mcp). You can also define custom harnesses under `harnesses:` in `fleet.yaml`.

| Capability | Codex CLI | Claude Code | Antigravity |
| --- | --- | --- | --- |
| Managed Rule Sync (`keel method sync`) | `~/.codex/AGENTS.md` | `~/.claude/CLAUDE.md` + `rules/` | `~/.gemini/GEMINI.md` |
| Transcripts & Skill Telemetry | Local JSONL scan (redacted) | Local JSONL scan (redacted) | Local session scan (redacted) |
| Account & Hook Hygiene | Profile + `hooks.json` | Profile + `settings.json` | Profile metadata |

---

## Build and Run

Requires Rust and Cargo `1.100+`:

```sh
cargo build --locked
export PATH="${CARGO_TARGET_DIR:-$PWD/target}/debug:$PATH"
keel governor status --json
cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked
```

---

## Docs & OSS Packaging

- **Adoption & Adapter Swap Guide:** [ADOPTION.md](ADOPTION.md) — Level 1/2/3 setup, `glass` / `session_backend` swaps, troubleshooting.
- **Full CLI, Config & HTTP API Reference:** [docs/cli-reference.md](docs/cli-reference.md).
- **Architecture & Security:** [docs/context.md](docs/context.md) · [docs/design.md](docs/design.md) · [docs/security-model.md](docs/security-model.md) · [docs/specs/README.md](docs/specs/README.md).
- **Standalone Export:** [docs/standalone-export.md](docs/standalone-export.md).
