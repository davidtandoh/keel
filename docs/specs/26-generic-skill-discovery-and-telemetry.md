# 26 · Generic cross-host skill discovery and coverage-aware telemetry

Status — Implemented

Decision record — ADR-0027

## Problem

1. Skill discovery (`method.rs`) ignores repository-local `.claude/skills` / `.agents/skills` / `.codex/skills` / `.cursor/rules`, Cursor (`~/.cursor/`), plugin directories, env-overridden config homes (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_CONFIG_HOME`), user-defined `fleet.method.skill_roots`, and standalone `~/.claude/agents/*.md`, while showing PAK-only `core.md not set` and zeroed `Playbooks · 0` chrome to non-PAK users.
2. Telemetry (`method/telemetry.rs`) only scans default local directories on the controller with tight bounds (`ANTIGRAVITY_SESSIONS = 16`, `SESSION_FILES = 100`), skipping remote SSH hosts, alternate local profiles (`.claude_*`, `.claude-*`), and Kiro/Cursor transcripts.
3. Unsampled skills are labeled `Unused` (`89 unused`) without showing sample scope, and `Method` vs `Flows` disagree (`89 unused` vs `94 dormant`).

## Requirements

### 1. Multi-Scope Generic Discovery (`method.rs`, `schema.rs`)

- Add optional `method: { kit_root, skill_roots }` config in `schema.rs` validated by `valid_factory_path`.
- Discover skills across user harness homes (including Cursor and plugin directories), env overrides, `method.skill_roots`, and scanned workspace project repositories, annotating each skill with `scope` (`global | project | plugin`), `origin` (`custom | plugin | symlink`), and optional `project`.
- Auto-discover subagents across `~/.claude/agents/*.md` and project `.claude/agents/*.md`.
- Expose `pak_configured` so Studio suppresses noisy zeroed PAK catalog pills for standalone/non-PAK teams while keeping core instruction files first-class.

### 2. Cross-Host & Multi-Profile Telemetry (`method/telemetry.rs`, `advise.rs`)

- Auto-discover local alternate harness profile directories (`~/.claude-*`, `~/.claude_*`, `~/.codex-*`), scan available Kiro/Cursor transcripts, raise `ANTIGRAVITY_SESSIONS` cap (`64`), and aggregate `HostTelemetry` across reachable SSH fleet hosts via `keel method telemetry --json`.
- Emit structured `telemetry_coverage` (`hosts_sampled`, `hosts_total`, `sessions_scanned`, `is_partial`, `summary`) and introduce `not_seen_in_sample` when coverage is partial instead of claiming verified `unused`.
- Align `advise.rs` `backpass_hygiene` counters (`active_skills`, `dormant_skills`, `not_seen_in_sample`, `unused_skills`) with `method.rs` so **Method** and **Flows** display consistent numbers.

## Verification

- `keel/tests/spec26_generic_skills_projects.rs` verifying repo-local/Cursor/plugin/env discovery, `scope`/`origin`, `HostTelemetry` multi-host merge, partial-coverage `not_seen_in_sample` labeling, and Method/Flows parity.
