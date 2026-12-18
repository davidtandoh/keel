# 30 · Shareable `keel report --share` & interactive Quiet Craft `/keel` landing page

Status — In progress

The shareable report shipped under ADR-0031. The separate product site
and hosted skill still need verification outside this repository.

## Problem

Visitors exploring Keel on the owner product site and developers wanting to share their multi-agent setup lack (1) an anonymized, strict-allowlisted `keel report --share` export that never leaks local paths, usernames, or private hosts, and (2) an interactive Quiet Craft product page paired with a hosted `SKILL.md` endpoint.

## Requirements

### 1. Anonymized `keel report --share` (`keel/src/report.rs`, `keel/src/main.rs`)

- Support `keel report --share` with `--format markdown|json|svg` (defaulting cleanly when `--receipts-dir` is omitted by resolving `~/.keel/receipts` or synthetic/empty summary defaults rather than failing on required flags) and optional `--out <path>`.
- Strictly allowlist output fields to aggregate telemetry only:
  - Total harnesses/sessions observed, online host count, total active/idle workers, overall governor band, skill coverage ratio, and per-harness aggregate share counts.
  - Canonical JSON schema (`schema_version`, `kind: "keel.share.v1"`, aggregate counters/ratios only), concise copy-ready Markdown summary card, and self-contained Quiet Craft SVG card (`viewBox`, warm-stone / charcoal palette, crisp tabular typography, zero external font/network fetches).
- Enforce complete privacy: zero OS usernames, filesystem paths, hostnames, Tailscale names, IP addresses, PIDs, prompts, or secrets in any format (`markdown`, `json`, `svg`), tested explicitly in `keel/tests/spec30_report_share.rs` against seeded dirty fixtures.

### 2. Interactive Quiet Craft `/keel` Page & Hosted `SKILL.md` (`personal_site`)

- Update the owner product site `/keel` route using the Quiet Craft token palette and typography rules:
  - Crisp 6-word hero headline embracing single-workstation through always-on SSH/Tailscale multi-box setups.
  - 3-tab copyable install switcher (`Homebrew`, `curl | sh`, and `Agent SKILL.md`: `Read <hosted-SKILL-URL> and install Keel`) backed by `public/keel/SKILL.md` synced from `keel/SKILL.md`.
  - Interactive HTML/CSS Studio preview widget (tabbed Overview / Workers / Recovery preview + Light/Dark toggle) and sample anonymized `keel report --share` card without dense prose walls.
- Publish cleanly via an unmerged PR on `personal_site` (`npm run build` green).

## Verification

- `cargo test --locked spec30_report_share` verifies Markdown, canonical JSON, Quiet Craft SVG validity, and strict absence of dirty hostnames/usernames/paths/secrets.
- `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, and `cargo test --locked -- --test-threads=4` pass.
- `npm run build` passes cleanly in `personal_site` worktree.
