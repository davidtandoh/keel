# 35 · Fleet security layer, opt-in box watchdog, and generic OSS sensors

Status — Implemented

Decision record — ADR-0036

## Problem

Coding agents frequently modify MCP server definitions, local tool hooks, and workspace files across multiple boxes. Without a dedicated built-in check and guided open-source sensor setup, exposed listeners, stale symlinks, unpinned MCP configurations, or leaked identifiers go undetected until manually audited.

## Requirements

### 1. Three-Tier Security Model (`keel/src/security.rs`, `schema.rs`)

- **Tier 1 (Pure-Rust Scan):** Deterministic, bounded local audit checking:
  - Plaintext secret/token patterns and private path/hostname leakage in shareable outputs and repo metadata.
  - Unpinned or suspicious MCP server command definitions in standard harness config files (`claude`, `codex`, `cursor`, `kiro`, antigravity client dirs) using bounded reads (`<= 256 KiB`, symlink refusal).
  - Unexpected loopback/wildcard bindings or unsafe world-writable/symlinked Keel state files.
- **Tier 2 (Opt-In Box Watchdog):** Plan → Confirm generation of native user-space scheduled scan manifests (`launchd` plist on macOS, `systemd --user` service + timer on Linux), disabled by default with zero remote daemon requirement.
- **Tier 3 (Generic OSS Sensor Catalog & Bootstrap):** Open-set `SecuritySensorRecipe` registry supporting:
  - `osquery` (SQL system state & persistence queries)
  - `mcp-scan` (MCP server & prompt-injection scanner)
  - `falco` (runtime syscall anomalies on Linux worker boxes)
  - `lulu` (macOS outbound firewall rules)
  - `lynis` (host hardening & CIS baseline audit)
  Each descriptor exposes prerequisites (`requires`), detected gaps (`missing_prerequisites`), and safe `--dry-run` / `--apply` bootstrap commands.

### 2. CLI & API Surface (`main.rs`, `ui.rs`, `actions.rs`)

- CLI subcommands:
  - `keel security scan [--config <path>] [--json]`
  - `keel security sensors [--json]`
  - `keel security bootstrap --sensor <id> [--dry-run|--apply] [--json]`
  - `keel security watchdog --enable|--disable [--interval <sec>] [--dry-run|--apply] [--json]`
- Studio endpoints & guarded actions:
  - `GET /api/security` returning `{ status, posture, findings, watchdog, sensors }` with redaction (`~` home redaction, no raw secrets in finding details).
  - Guarded Plan → Confirm actions: `security.scan`, `security.bootstrap`, `security.watchdog`.
- Studio **Security** view displaying posture counters (`hostnames_leaked`, `paths_leaked`, `secrets_leaked`, `open_findings`), categorized findings table, Tier 2 watchdog control, and Tier 3 sensor bootstrap cards.

## Verification

- `cargo test --locked --test spec35_security_layer` covers Tier 1 built-in scan checks, symlink/oversize bounds, secret redaction, Tier 2 watchdog dry-run/apply planning, Tier 3 sensor prerequisite detection, CLI JSON parity, and `GET /api/security` + action plan/confirm flows.
- `cargo test --locked checked_in_schema_matches_generator` and `cargo test --locked public_tree` pass.
