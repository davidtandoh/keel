# 37 · Tailscale peer health telemetry and verified SSH host-key seeding (Phase 1)

Status — Implemented

Decision record — ADR-0038

## Problem

Keel parses `tailscale status --json` during host discovery yet discards `Online`, `LastSeen`, `KeyExpiry`, and direct/relay path state, while still requiring raw trust-on-first-use prompts even when coordination advertises `sshHostKeys`.

## Requirements

### 1. Passive Peer Health Telemetry (`discover.rs`, `host.rs`, Studio `Machines` / `Workers`)

- Parse optional `Online`, `LastSeen`, `KeyExpiry`, `Relay`, and `PeerRelay` fields from bounded `tailscale status --json` outputs without changing CLI timeouts or external side effects.
- Classify `path_kind` (`direct | peer_relay | derp | unknown`) and `key_expiring_soon` (`KeyExpiry < 7d` from current UTC), exposing optional `tailscale_health` metadata on discovered/probed hosts.
- Render compact badges (`Key expires <7d`, `Offline`, `Direct` / `Peer Relay` / `DERP`) in Studio **Machines** and **Workers** cleanly when present.

### 2. Verified `sshHostKeys` TOFU Relief + Rotation & Conflict Guards (`discover.rs`, `ssh.rs`, `actions.rs`, `AddMachineModal.tsx`)

- Parse peer `sshHostKeys` strings (`["ssh-rsa ...", "ecdsa-sha2-nistp256 ...", "ssh-ed25519 ..."]`), selecting the strongest supported key (`ssh-ed25519` > `ecdsa-sha2-nistp256` > `ssh-rsa`) and computing canonical `SHA256:...` base64 OpenSSH fingerprints.
- Cross-check coordination `sshHostKeys` against existing `~/.config/keel/known_hosts` entries and live probe host keys:
  - Clean / unrecorded match marks `HostKeyOffer.source = "tailscale_coordination"` with `rotation_detected = false` and `conflict_detected = false`.
  - Mismatch against an existing `known_hosts` entry (`HostKeyChanged`) sets `rotation_detected = true` and `previous_fingerprint`, **failing closed** unless `confirm_key_rotation: true` is passed explicitly in `host.onboard` `Plan → Confirm`.
  - Disagreement between live SSH daemon key and coordination `sshHostKeys` sets `conflict_detected = true` with an explicit conflict notice and requires `confirm_key_rotation: true`.

### 3. Consolidation Alignment (Day-0 Progressive Disclosure & `--demo` Incident Continuity)

- Keep Day-0 collapsed rail focused on `CORE_VIEWS = ["overview", "workers", "machines", "flows"]`, preserving all 10 workspaces under `"Show more views"`.
- Ensure `--demo` connects `Overview` (`Needs You`) → `Workers` → `Flows` (`alternating_cycle`) → `Workers` (`Plan → Confirm` Takeover lease) as one continuous incident.

### Deferred & Excluded

- Deferred to separate ADRs (v1.1+): Serve identity + Grants RBAC, on-demand `tailscale ping`, read-only Tailnet Lock posture, generalized `svc:` Serve presets.
- Cut: Taildrop handoff, heuristic ACL-drift checks without admin APIs, Taildrive, `tsrecorder`, Funnel, mandatory `tsnet`.

## Verification

- `cargo test --locked --test spec37_tailscale_phase1` covers `sshHostKeys` preference order & SHA-256 fingerprint calculation, clean TOFU relief via Plan → Confirm, key-rotation fail-closed refusal + explicit `confirm_key_rotation`, OpenSSH vs Tailscale-SSH conflict detection, `< 7d` expiry + `PeerRelay`/`DERP` parsing, and `--demo` single-incident takeover.
- Studio Vitest tests verify 4-view `CORE_VIEWS`, `tailscale_health` badges, and `AddMachineModal` rotation/conflict checkbox gating.
- `cargo test --locked public_tree` passes.
