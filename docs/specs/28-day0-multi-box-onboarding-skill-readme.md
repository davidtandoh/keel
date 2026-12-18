# 28 · Single-host & multi-box Day-0 onboarding, SKILL.md, and public README overhaul

Status — Implemented

Decision record — ADR-0029

## Problem

Visitors landing on the public Keel repository encounter architectural prose and a full academic pilot table before seeing a 30-second path to value, and no hosted `SKILL.md` lets Claude Code, Codex, or Antigravity install and configure Keel on their behalf. At the same time, framing must honor both solo-laptop users and developers running coding agents across always-on workstations and Linux boxes over SSH/Tailscale.

## Requirements

### 1. Hosted Agent Install (`keel/SKILL.md`)

- Add `keel/SKILL.md` suitable for raw GitHub / web hosting (`Read <raw-SKILL-URL> and install Keel`).
- Instruct the agent step-by-step to detect OS/arch, install via Homebrew (the public Homebrew tap) or signed `install.sh`, verify via `keel doctor`, launch `keel ui`, and optionally discover/add SSH/Tailscale boxes (`keel host discover` + `keel host add <target> --apply`, or Studio **Add machine**) without remote daemons.
- Keep `keel/SKILL.md` free of personal identifiers, hostnames, or local paths.

### 2. Scannable Public README & Pilot Doc Separation (`keel/README.md`, `keel/docs/pilot-v01.md`)

- Open `keel/README.md` with a concise, high-signal value proposition covering **one laptop or a multi-machine fleet of always-on Mac minis and Linux boxes over SSH/Tailscale**: unified quotas across Claude Code / Codex / Antigravity / Cursor / Kiro, live worker glass & terminal takeover, host pressure & recovery, and skill telemetry.
- Provide a 30-second Quick Start with three paths: 1-line Homebrew, `install.sh`, and 1-prompt `SKILL.md` agent install.
- Use scannable 1–2 line feature descriptions and crisp visual slots (pointing to checked-in `docs/assets/*.png` images ready for Wave 2 screen-to-screen GIF replacement without broken links).
- Move the extended Pilot v0.1 (`N=1`) methodology and metrics into `keel/docs/pilot-v01.md` and keep a brief, honest 4-line summary + link in `README.md`.
- Keep optional ecosystem tooling (`keel-pack`, `keel-adapters`, REx/Herdr/Omnigent) in a clean "Integrations & Adapters" table rather than front-loading internal jargon.

## Verification

- `python3 keel/tests/test_standalone_links.py` (when present) and `cargo test --locked public_tree` pass with zero broken relative links and zero personal identifiers.
- `python3 scripts/check_keel_records.py --before 28` passes.
