---
name: keel
description: Install Keel, verify workstation readiness, launch Keel Studio, check fleet security posture, and optionally connect always-on SSH/Tailscale machines with zero remote daemons.
---

# Install and Set Up Keel

Follow these steps in order when asked to install or set up Keel on a developer workstation or multi-machine fleet.

## 1. Detect OS and architecture

Run `uname -s` and `uname -m` to confirm the machine is on a supported target:

- **macOS:** `Darwin` (`arm64` / Apple Silicon or `x86_64` / Intel)
- **Linux:** `Linux` (`x86_64` or `aarch64` / `arm64`)

If the platform is unsupported, report the OS/architecture and stop.

## 2. Install the `keel` binary

Choose the first available method:

### Option A — Homebrew (macOS or Linuxbrew)

If `brew` is installed:

```sh
brew install davidtandoh/tap/keel
```

### Option B — Verified shell installer (`~/.local/bin/keel`)

Downloads the release archive for your OS/arch, verifies `SHA256SUMS`, and atomically installs into `$HOME/.local/bin`:

```sh
curl -fsSL https://raw.githubusercontent.com/davidtandoh/keel/main/packaging/install.sh | sh -s -- --repo davidtandoh/keel --version v0.2.0
```

If `$HOME/.local/bin` is not in `PATH`, add `export PATH="$HOME/.local/bin:$PATH"` to the user's shell profile (only after confirming with the user) and in the current shell session.

Confirm the binary works:

```sh
keel --version
```

## 3. Verify readiness

Run the built-in diagnostic check:

```sh
keel doctor
```

- On a fresh machine with no `~/.config/keel/fleet.yaml`, Keel uses local defaults automatically—no config file is required on day one.
- `keel init` is non-interactive by default and prints a YAML preview without prompting (there is no `--non-interactive` flag). To write a manifest on disk, use `keel init --write` (creates `~/.config/keel/fleet.yaml` without overwriting) or `keel init --profile laptop --output ~/.config/keel/fleet.yaml --apply` after confirming.

## 4. Launch Keel Studio

Start Studio locally:

```sh
keel ui
```

Tell the user to open `http://127.0.0.1:7420` in their browser. Pass `keel ui --read-only` if they prefer loopback controls locked. On `main` and source builds, `keel ui --demo` serves synthetic fixture data offline.

## 5. Optional — Expand to always-on SSH / Tailscale machines

Keel connects to additional macOS workstations and Linux servers agentlessly over SSH or Tailscale—no daemon runs on remote machines.

1. Check `keel host --help` for the subcommands supported by the installed version:
   - If `discover` is listed (`main` / `>= v0.2.0`), run:

     ```sh
     keel host discover
     ```

   - Ask the user which machine to add (or let them click **Add machine** inside Studio). Preview first, then apply only with user confirmation:

     ```sh
     # On main / >= v0.2.0:
     keel host add <target>
     keel host add <target> --apply

     # Otherwise inspect exact flags supported by the installed version:
     keel host add --help
     ```

     Adding a host creates `~/.config/keel/fleet.yaml` automatically if needed (when applying on `v0.1.1`, run step 3's `keel init --profile laptop --output ~/.config/keel/fleet.yaml --apply` first if `fleet.yaml` does not exist yet).

     On a tailnet, Keel compares the `sshHostKeys` that Tailscale advertises for the peer with `~/.config/keel/known_hosts` and the live SSH key. If the preview reports a rotated or conflicting host key, stop and show the user both fingerprints. Confirm the rotation only when the user says the change is expected. **Machines** and **Workers** in Studio also show each peer's path (`Direct`, `Peer Relay` or `DERP`), `Offline` and `Key expires <7d` badges.

2. Verify SSH reachability and remote host metrics (`keel host probe --host <id>` or `keel status`):

   ```sh
   keel status --config ~/.config/keel/fleet.yaml
   ```

3. For portable preferences, preview `keel fleet sync --include-profiles --dry-run --json`.
   Review permission changes, trusted workspace additions and missing assets with the user.
   Only after approval, replace `--dry-run` with `--apply` and check the receipt.
   Keep sign-in and host identity local.

   For a redacted preview, call `keel_fleet_sync_plan` with no arguments.
   Set `include_profiles` to `false` to skip the profile snapshot.
   Check `tools/list` on the installed Model Context Protocol (MCP) server.
   The current [registry](docs/cli-reference.md#model-context-protocol-mcp) has 25 tools.
   Of these, 21 are read-only (20 Read tools and `keel_action_catalog`).
   See the [capability matrix](docs/cli-reference.md#model-context-protocol-mcp) for intentional MCP exclusions and CLI-only commands.
   The two Propose tools store pending requests for human review.
   `keel_action_plan` saves a single-use grant. Get the user's approval
   for the preview before calling `keel_action_apply` with `apply: true`.

## 6. Optional — Choose a tracing backend and review agent loops

Keel reads coding-agent traces, detects loops (for example an alternating `edit ↔ cargo test` cycle), and pins findings to a Retro eval ledger. `local` is the default and needs no server. If `keel tracing --help` does not list `bootstrap`, the installed version predates these commands; skip this step.

1. List the backends and their local prerequisites:

   ```sh
   keel tracing backends
   ```

2. Ask the user which mode to use: `local` (default), `keel-hub` (a Rust OTLP collector on an always-on box, tailnet-only), or an external add-on (`langfuse`, `phoenix`, `mlflow`, `otlp`). Preview the setup first:

   ```sh
   keel tracing bootstrap --backend <local|keel-hub|langfuse|phoenix|mlflow|otlp> --host <host> --config ~/.config/keel/fleet.yaml --dry-run
   ```

   Apply only after the user confirms the preview: rerun the same command with `--apply` in place of `--dry-run`. Keep the same `--config` so the applied plan matches the preview.

3. Review skill health, pinned trace findings, and offline evaluations:

   ```sh
   keel retro eval --json
   keel retro ratchet --json
   keel retro hygiene --config ~/.config/keel/fleet.yaml
   ```

   `eval` summarises frozen eval cases by category, `ratchet` lists guard-first proposals and `hygiene` audits instructions and skills. `keel backpass` and `keel skill-review` are aliases for `keel retro`. In Studio, use **Tracing → Pin to Eval** and **Method → Skill heatmap** for the same data.

## 7. Optional — Check fleet security posture

Keel checks agent-edited files in three tiers ([walkthrough](docs/assets/security-posture.gif)). If `keel security --help` is unavailable, the installed version predates these commands; skip this step.

1. Run the built-in Tier 1 scan. It checks shareable outputs and harness MCP definitions for leaked secrets, paths and hostnames, unpinned MCP commands and unsafe Keel state files:

   ```sh
   keel security scan --json
   ```

   Report `hostnames_leaked`, `paths_leaked`, `secrets_leaked` and `open_findings` to the user. Never print a raw secret from a finding.

2. List the Tier 3 open-source sensors (`osquery`, `mcp-scan`, `falco`, `lulu`, `lynis`) and the prerequisites missing on this machine. Preview one sensor before suggesting anything:

   ```sh
   keel security sensors
   keel security bootstrap --sensor <id> --dry-run
   ```

   `bootstrap` only checks prerequisites and never installs software. Leave any install to the user.

3. Offer the opt-in Tier 2 watchdog, a user-level `launchd` agent on macOS or a `systemd --user` timer on Linux. Preview it and apply only after the user agrees:

   ```sh
   keel security watchdog --enable --dry-run
   ```

## 8. Optional — Compose a Method Pack

In Studio, open **Setup Hub → Method Kit & Skills** to choose the rules, skills, playbooks, design pack and hooks to install. Keep the **L0 context budget** meter under its `100`-line budget, then use **Preview Method Pack** to review the diff before confirming.

## Guardrails

- Never write private hostnames, usernames, IP addresses, or secrets into repository files.
- Never bypass SSH host-key verification or install background daemons on remote hosts.
- Always preview (`keel init`, `keel host add <target>`, `keel housekeep --dry-run`, `keel security watchdog --enable --dry-run`) before passing `--write` or `--apply`.
- Never accept a rotated or conflicting SSH host key, or install a security sensor, without the user's explicit confirmation.
