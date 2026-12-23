# Keel Adoption & Pluggable Adapter Guide

Keel provides fleet oversight across Projects, Workers, Method, Tracing, Security, and System Health. Machine readiness (`keel governor`) supplies the load-bearing proof under load: new work must fit the available resources.


Start on one laptop. Add a station when you need a second machine or a different worker interface. Add Linux workers or more stations at worker-node setup.

## What changes when you switch adapters?

Keel keeps host limits, permissions and worktree leases separate from the tools you use to watch and control workers. The examples use `~/.keel/` for state and `~/.config/keel/fleet.yaml` for your active configuration.

- **Worker interface** (`glass.adapter`) defaults to `terminal`. This slot selects the program used to view a worker.
- **Session backend** (`session_backend.default`) defaults to `auto`. This slot selects the program that manages panes for watch, takeover and handback.

You can select `herdr` in either slot or both. With Herdr as the interface and `tmux` as the backend, Keel checks the Herdr executable and uses tmux for pane operations. With `terminal` and a `herdr` backend, the local shell remains the interface. Changing the interface leaves backend selection alone.

Test changes in a separate `fleet.yaml` before applying them to your active configuration.

```sh
keel adapter list --config fleet.yaml --json
keel adapter check --config fleet.yaml --json
keel adapter render --config fleet.yaml --json
```

`keel adapter check` exits nonzero on policy violations and reports missing local binaries as `unavailable`. Check the status of the selected adapter even when the command exits successfully. The check does not attach to a live pane.

---

## Single-host setup — Zero Extra Infrastructure (Single Host)

Use single-host setup on one macOS or Linux workstation. No SSH, database, daemon, or collector is required.

1. **Generate a calibrated manifest** (or run `keel ui` directly with no manifest for local-only diagnostics):

   ```sh
   mkdir -p "$HOME/.config/keel"
   keel init --profile laptop --output "$HOME/.config/keel/fleet.yaml" --apply
   ```

   Alternatively, start from [`profiles/laptop.yaml`](profiles/laptop.yaml) or discover local repos and tools with:

   ```sh
   keel onboard init --rung 1 --workspace . --output "$HOME/.config/keel/fleet.yaml" --dry-run --json
   ```

2. **Check prerequisites and admission state:**

   ```sh
   keel doctor --config "$HOME/.config/keel/fleet.yaml" --json
   keel governor status --config "$HOME/.config/keel/fleet.yaml" --json
   ```

3. **Launch Keel Studio.**

   ```sh
   keel ui --config "$HOME/.config/keel/fleet.yaml"
   ```

   Open `http://127.0.0.1:7420`. For an isolated sandbox, run `keel demo --dir ./keel-demo --apply`.

4. **Optional — review host cleanup.** In another terminal, preview the candidates.

   ```sh
   keel housekeep --config "$HOME/.config/keel/fleet.yaml" --dry-run --json
   ```

   Continue only if you want to delete eligible caches, stale leases, clean unowned worktrees and scratch clones. Large databases and dirty worktrees require separate review.

   ```sh
   keel housekeep --config "$HOME/.config/keel/fleet.yaml" --apply --tier safe --json
   ```

5. **Optional Starter Method Pack (`keel-pack`):** Install harness-neutral engineering skills and pre-tool/hygiene hooks into Codex CLI, Claude Code, or Antigravity via `keel method sync --source <path-to-keel-pack> --harness all` (preview first, add `--apply` when ready).

---

## Multi-host setup — Multi-Host SSH Fleet & Optional Telemetry

Multi-host setup supports one station and an optional laptop. Start from the single-host setup laptop to add a remote station, or use the [single-station example](profiles/mac-mini-station.yaml).

### 1. Add a remote station

For a station on Tailscale, replace `work-station` with its network name and `worker` with its non-root account. Preview the SSH setup and manifest change together. Use `host onboard` to raise the laptop manifest to multi-host setup. The simpler `host add` command preserves the current `rung` value.

```sh
keel host onboard --config "$HOME/.config/keel/fleet.yaml" \
  --id station --profile station --user worker --host work-station --dry-run --json
```

Review the plan. Replace `--dry-run` with `--apply` to save the manifest. The SSH setup steps remain manual. Onboarding a `linux-worker` or a second station promotes the fleet to worker-node setup. See the [VPS](profiles/ubuntu-vps.yaml) and [Kubernetes worker](profiles/k8s-worker.yaml) examples.

After you verify the SSH host key and set up noninteractive authentication, check the connection.

```sh
keel host probe --config "$HOME/.config/keel/fleet.yaml" --json
keel status --config "$HOME/.config/keel/fleet.yaml" --json
keel workers --config "$HOME/.config/keel/fleet.yaml" --json
```

### 2. Sync Method & Profiles Across Hosts

Preview and apply directory setup, Spotlight exclusions (macOS), and instruction projections across your fleet:

```sh
keel fleet sync --config "$HOME/.config/keel/fleet.yaml" --dry-run --json
keel fleet sync --config "$HOME/.config/keel/fleet.yaml" --apply --json
```

### 3. Optional Telemetry & Redacting OTLP Collector

Tracing is strictly opt-in. Keel supports `engine: mlflow` (default) or `engine: otlp` under `topology.tracing`:

```yaml
topology:
  tracing:
    engine: otlp            # or mlflow
    primary_host: station
    bind_mode: tailnet-only # use loopback when export_from is empty
    port: 4318
    export_timeout_ms: 2000
    spool_max_mb: 50
    export_from: [local]     # the laptop ID from keel init
```

Render and verify host configuration files (`tracing-server.env`, `tracing-exporter.env`, `claude-settings-patch.json`, `codex-otel-snippet.toml`) before activating any service unit:

```sh
keel plan --config "$HOME/.config/keel/fleet.yaml" --state-dir ~/.keel --json
keel apply --config "$HOME/.config/keel/fleet.yaml" --state-dir ~/.keel --apply --json
keel tracing status --config "$HOME/.config/keel/fleet.yaml" --json
keel tracing canary --config "$HOME/.config/keel/fleet.yaml" --apply --json
```

If you use the standalone `keel-adapters` OTLP noise-filter & redactor recipe, place it on loopback (`127.0.0.1`) so secrets are scrubbed and idle server polls are suppressed before spans leave the host.

---

## Adapter recipes for multi-host and worker-node setups

### Switch the worker interface from Terminal to T3 Code

Single-host setup uses the default `terminal` interface. To select `t3code`, `herdr` or `omnigent`, use multi-host setup with exactly one `station` or use worker-node setup.

1. Save the following example as a separate `fleet.yaml`. It uses one local station. If adapting the Quick Start laptop file, set `rung` at the top level and change `hosts.local.profile` to `station`. Keep your existing resource limits. If you already added a remote station, leave the laptop profile intact and change only the `glass` setting.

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

2. Run `keel adapter check --config fleet.yaml --json`. Find the `glass` entry and check for `choice: t3code` and `status: ready`. If the status is `unavailable`, verify that `t3 --version` succeeds on your path. For Herdr or Omnigent, change just `glass.adapter` and check `herdr --version` or `omnigent --version`.
3. Once the check reports `ready`, restart Studio with `keel ui --config fleet.yaml`. To return to the shell, choose `terminal`. Remove `topology.control_plane` only if you also want to disconnect the control plane.

### Choose a session backend

With `auto`, Keel selects the first available backend in order of preference — `herdr`, `rex`, then `tmux`. If none is available, takeover is disabled. To pin a backend instead, replace the top-level `session_backend` block with one like this.

```yaml
session_backend:
  default: tmux
  idle_detach_secs: 900
```

| `default` | Effect |
| --- | --- |
| `auto` | Restore automatic selection. |
| `herdr` | Use Herdr panes. Set `herdr_bin` if the executable has a different name. |
| `rex` | Use the Rex daemon. Set `rex_url` to its loopback address. |
| `tmux` | Use tmux panes. |
| `none` | Disable takeover and keep read-only diagnostics. |

Override the backend for one host under `hosts.<id>.session_backend`. Choosing `herdr` in both slots uses Herdr for both jobs. A successful glass probe alone does not verify pane access.

### Swap `knowledge`, `secrets`, `previews`, and `front_door`

```yaml
# Knowledge store: git-markdown-fts (default) | obsidian-vault | hybrid-vector | external-mcp
knowledge:
  adapter: git-markdown-fts     # or obsidian-vault
  source_path: ~/workspace/kb
  insertion_policy: proposal-first
  retrieval_policy: explicit-tool
  max_preload_tokens: 1500

# Secrets provider: keychain (macOS security / Linux secret-tool) | infisical (tailnet IP HTTPS)
secrets:
  provider: keychain

# Branch previews: tailscale-serve with tailnet-only exposure
previews:
  adapter: tailscale-serve
  enabled: false

# External coordinator front door: read-only Keel MCP, no direct shell or Tier-2 authority
front_door:
  adapter: external-relay
  enabled: false
```

Run `keel adapter render --config fleet.yaml --json` to verify all descriptors and safety invariants after editing any slot.

---

## Harness Setup (Verified Harnesses)

Keel verifies **Codex CLI**, **Claude Code**, and **Antigravity** across MCP registration, `keel method sync`, bounded session search, and skill telemetry.

### Register Read-Only Keel MCP

- **Codex CLI:**

  ```sh
  codex mcp add keel -- "$(command -v keel)" mcp --config "$HOME/.config/keel/fleet.yaml"
  ```

- **Claude Code:**

  ```sh
  claude mcp add --transport stdio keel -- "$(command -v keel)" mcp --config "$HOME/.config/keel/fleet.yaml"
  ```

- **Antigravity:** Add to `mcp_config.json` (Manage MCP Servers -> View raw config):

  ```json
  {
    "mcpServers": {
      "keel": {
        "command": "/path/to/keel",
        "args": ["mcp", "--config", "/path/to/fleet.yaml"]
      }
    }
  }
  ```

Omit `--config ...` if you want local-only diagnostics without SSH fleet probes. Ask your assistant to call `keel_doctor` to confirm the connection.

---

## Studio Troubleshooting & Safety Controls

| Symptom | Likely Cause | Fix |
| --- | --- | --- |
| Optional feature shows setup hint instead of green | `tracing`, `front_door`, or the `KEEL_QUOTA_CMD` quota adapter is unconfigured or not on `PATH` | Expected Day-0 degradation. Configure the slot in `fleet.yaml` or ignore if unused; Keel distinguishes unconfigured from failed services. |
| Action confirm returns `403` or CSRF error | Missing `X-Keel-Token`, mismatched loopback `Origin`, or expired 5-minute plan | Reload `/` on `http://127.0.0.1:7420`, or re-plan (`POST /api/actions/plan`) and confirm within 5 minutes. |
| Action POST blocked over Tailscale Serve | Tailnet mutations are disabled by default | Start `keel ui --allow-tailnet-actions` with `KEEL_TAILNET_TOKEN` (>=24 chars) and send `Authorization: Bearer`. Keep `--read-only` for untrusted viewers. |
| Governor stays `RED` unexpectedly | Missing RAM/disk metric (`null`), active memory pressure, or swap/disk below threshold | Run `keel governor status --json` to inspect `reasons`, then preview cleanup with `keel housekeep --dry-run --json` if disk space is low. |
| Need immediate halt on new spawns | Runaway loop or maintenance window | Run `keel stop --block-new --reason "Maintenance"` (and `keel stop --clear` to resume). |
| Clean removal of hooks & timers | Ejecting Keel from a host | Preview with `keel eject --config fleet.yaml --json`, then run `keel eject --config fleet.yaml --apply` (preserves repos, Git history, skills, and KB). |

For full CLI subcommands, HTTP API endpoints, and spec references, see [`docs/cli-reference.md`](docs/cli-reference.md) and [`docs/context.md`](docs/context.md).
