# 23 · Fleet discovery and zero-friction UI onboarding

Status — Implemented

Phase 1 shipped under ADR-0024. [Spec 25](25-workers-glass-and-setup-hub.md)
adds controller-side release verification and deployment for Phase 2.
Publishing signed archives remains a separate release step.

## Problem

Adding a second machine to Keel today requires manual `--config <PATH>` flags on every `host` and `fleet` subcommand, 5+ mandatory flags on `keel host onboard`, manual SSH config/known_hosts editing, blind exit `255` SSH errors without diagnostics, and zero onboarding UI in Studio. Meanwhile, cross-OS installation (`macOS arm64` controller → `linux x86_64` worker) fails unless Cargo and a source checkout exist on the worker.

## Goals

1. Let operators discover Tailscale peers and direct `~/.ssh/config` aliases from both `keel host discover` and Studio (**Add machine**) with zero terminal archaeology.
2. Reduce multi-machine setup to **Select peer → Test & preview → Confirm & add**, auto-creating `~/.config/keel/fleet.yaml` (controller + worker with a valid schema `rung`) when absent.
3. Preserve Keel's agentless SSH threat model, zero new Cargo dependencies (`<= 10`), and zero mutations to `~/.ssh/config` or `~/.ssh/known_hosts` on the default path.
4. Close the preview-to-confirm TOCTOU gap in `FleetDeploySelf` by binding the previewed artifact SHA-256 inside the approved `Action`.

## Non-goals

- Running a persistent `keeld` daemon on workers, QR/phone pairing, or syncing a multi-controller host registry.
- mDNS/Bonjour LAN scanning or invoking `ssh -G` during passive discovery.
- Collecting SSH passwords or private keys inside Studio.
- Relaxing SSH verification (`StrictHostKeyChecking=no` / `accept-new`).

## Phase 1 Contract (Immediate)

### 1. Default XDG Configuration & Auto-Seeding

- `--config` becomes optional on `keel host` (`list`, `probe`, `add`, `discover`, `onboard`) and `keel fleet` (`sync`, `deploy-self`), as well as Studio `actions::config_path` for `fleet.sync`, `fleet.deploy_self`, `tracing.canary`, and `host.onboard`.
- When omitted, read commands require an existing trusted file from `discover_config()` (`$XDG_CONFIG_HOME/keel/fleet.yaml` or `~/.config/keel/fleet.yaml`).
- Write commands (`host add --apply`, `host.onboard` confirm) resolve `user_config_path()` even when missing and auto-initialize a valid v2 manifest containing the local controller (`local`, `connection: local`) and the new remote host with a schema-valid `rung` (`2` for `station` + optional `laptop`, `3` otherwise).
- `ui.rs::Manifest::load(None)` dynamically checks `discover_config()` so Studio reflects a newly created XDG manifest without restarting the daemon.

### 2. Unified SSH Command Builder, Isolated `known_hosts` & `stderr` Classification

- Unify all `Command::new("ssh")` builders (`process.rs`, `workers.rs`, `jobs.rs`) into `process::ssh_command`.
- Preserve `BatchMode=yes`, `StrictHostKeyChecking=yes`, `UpdateHostKeys=no`, `ControlPath=none`, `PermitLocalCommand=no`, `ClearAllForwardings=yes`, `ForwardAgent=no`, `ProxyCommand=none`, `ProxyJump=none`, `RemoteCommand=none`.
- Layer `-o UserKnownHostsFile="<xdg_keel_dir>/known_hosts ~/.ssh/known_hosts"` when the Keel config directory resolves safely so operator-confirmed host keys live cleanly in `0600` non-symlink `~/.config/keel/known_hosts`.
- Capture bounded `stderr` during onboarding probes and classify into `Ok`, `UnknownHostKey`, `HostKeyChanged`, `AuthDenied`, and `Unreachable`. Changed keys hard-fail with no overwrite UI.

### 3. Passive Discovery (`keel/src/discover.rs`)

- **Tailscale peers:** Parse `tailscale status --json` (`Self` excluded; mobile OS marked unsupported; infer `station` for macOS and `linux_worker` for Linux).
- **Literal SSH aliases:** Pure-Rust bounded lexical scan (`<= 64 KiB`) of regular, user-owned `~/.ssh/config` skipping wildcard patterns and marking stanzas containing `ProxyJump`, `ProxyCommand`, `LocalCommand`, `RemoteCommand`, or `Match exec` as unsupported (`ProxyJump=none` compatibility). Never invoke `ssh -G`.
- Merge and cross-reference against declared `fleet.hosts` (`in_fleet` flag).

### 4. Strict Loopback Studio Routes & Action Guard

- `GET /api/hosts/discover`: returns discovery metadata only (zero network/SSH calls; permitted in `--read-only`).
- `POST /api/hosts/probe` and `host.onboard` (`plan` / `confirm`): MUST pass `strict_local_authorized` (`!security.read_only && !forwarded(request) && loopback_host && local_origin && cookie && x-keel-token`). Never reachable via forwarded Tailnet requests even when `allow_tailnet_actions` is enabled.
- Probe targets must match either a server-discovered candidate or `valid_tailnet_host` with valid SSH syntax.
- `Action::FleetDeploySelf` records `expected_binary_sha256` during `plan` and re-verifies the binary digest before execution during `confirm`.

## Phase 2 Contract (Cross-OS Static Release Deployment — Follow-Up)

- Publish versioned `{aarch64,x86_64}-{apple-darwin,unknown-linux-musl}` release archives with `SHA256SUMS` + OpenSSH signature (`SHA256SUMS.sshsig`).
- Controller verifies `ssh-keygen -Y verify` + `component::digest` locally and pushes over `Target::shell_input`, gating `remote_cargo_build` behind `--from-source`.
