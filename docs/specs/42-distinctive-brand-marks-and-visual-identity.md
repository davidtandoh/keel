# Spec 42: Distinctive Iconography and Brand Marks Across Keel Studio

- **Linked ADR:** ADR-0043
- **Status:** Implemented
- **Approved:** 2026-12-17

## Problem

Keel Studio manages mixed fleets across multiple coding agents (Claude, Codex,
Antigravity / Gemini, Kiro, Cursor), trace backends (MLflow, Langfuse, Phoenix,
OTLP), operating systems (macOS, Linux), and platform adapters (Tailscale,
GitHub, Rex, Firstmate, Omnigent).

Today most of those entities — along with recurring operational concepts
(memory/disk/swap gauges, Git branches/worktrees, security watchdogs, trace
loops, worker controls, and action buttons) — render as plain text. On busy
views, operators have to read every label word-by-word instead of recognizing
a Codex worker, a Claude quota warning, a Linux host, a stale worktree, or a
destructive cleanup action at a glance.

Establishing a coherent, board-wide icon grammar (offline `<BrandMark />` logos
for agents/tools + consistent `lucide-react` domain/action icons + shared
`<StatusIcon />`) makes every Studio surface immediately scannable and visually
distinctive without adding prose or visual clutter.

## Requirements

### 1. Shared `<BrandMark />` Registry (`src/components/BrandMark.tsx`)

Create one typed, zero-dependency inline-SVG component accepting:

- `id: string` (normalized case-insensitively with alias mapping:
  `codex` / `openai`, `claude` / `anthropic`, `agy` / `antigravity` / `gemini`,
  `kiro` / `kiro-cli`, `cursor` / `cursor-cli`, `mlflow`, `langfuse`,
  `phoenix`, `otlp`, `tailscale`, `github`, `rex`, `firstmate`, `omnigent`,
  `darwin` / `macos`, `linux`).
- `size?: 14 | 16 | 20` (default `16`, optically balanced on a `24×24` or
  `16×16` pixel-aligned `viewBox`).
- `tone?: "muted" | "ink" | "accent"` (default `"muted"`/`currentColor`,
  preserving Quiet Craft contrast in both dark and light themes).
- **Open-set fallback:** Unknown IDs render a calm monochrome geometric
  monogram (first 1–2 uppercase characters in a `1px` rounded badge) — never a
  blank box or broken image.
- **Accessibility:** Default `aria-hidden="true"` when rendered next to visible
  text; accept optional `label` for standalone icon contexts.

### 2. Board-Wide Domain & Action Icon Grammar (`lucide-react`)

Standardize one central icon mapping across all workspaces so every concept
uses the same crisp `14–16px` (`strokeWidth={1.6}`) icon everywhere:

- **Resources & hardware:** CPU, RAM, swap, disk, network/tailnet, OS.
- **Work & code:** repository, Git branch, worktree, catalog entry, context hub,
  audit/eval.
- **Agents & execution:** worker process, watch/terminal, start, pause/stop,
  takeover, handback.
- **Tracing & Method:** trace run, loop alert, pin to eval, L0 instructions,
  L1 skills, L2 session vault, experiment.
- **Security & governance:** shield posture, watchdog schedule, sensor,
  lock/auth, human action tiers (check, create/preview, delete/cleanup, sync).

### 3. Consistent Placement Across Every Studio Workspace

Apply `<BrandMark />` and the shared domain icon grammar systematically across
all workspaces:

| Surface | Where icons and marks appear |
| --- | --- |
| **Overview** | Quota provider marks (Claude, Codex, Antigravity), machine OS + harness marks, resource gauge icons (RAM/swap/disk), Day-0 step & action icons |
| **Workers** | Worker roster harness marks, lifecycle/session icons, Watch/Takeover dock tabs, Start a worker agent selector (`Codex`, `Claude`) |
| **Tracing** | Trace pipeline source marks (Claude, Codex, Antigravity, Kiro) & store mark (MLflow / Langfuse / Phoenix), run timeline harness marks, loop & pin icons |
| **Decisions** | Harness/source marks beside host pills, severity & action verb icons (refresh, cleanup, sign-in, tune) |
| **Method** | L0 instruction rows per harness, L0/L1/L2 memory tier icons, skill health & Method Pack target harness marks, experiment delta icons |
| **Projects** | Stack/ecosystem marks (Rust, JS/TS, Python, Go, CI), Git branch, worktree, catalog, and context-hub checklist icons |
| **Machines, Network & Security** | Host OS marks (macOS / Linux), Tailscale & adapter marks (Rex, Firstmate, Omnigent, GitHub), watchdog & sensor shield icons |
| **Floor (2D Map)** | Subtle active-harness marks and machine-type icons inside 2D host nodes |

### 4. Visual Restraint & Engineering Invariants

- **Official brand colours with single-switch monochrome toggle:** `<BrandMark />`
  defaults to `BRAND_MARK_COLOR_MODE = "color"` (official brand colours for
  coloured brands — Claude terracotta, Codex blue-violet, Antigravity 4-colour
  gradient, Kiro violet, MLflow blue, OpenTelemetry indigo/amber, Phoenix
  flame, Linux Tux beak, and fleet tools — and theme-adaptive `currentColor`
  for natively monochrome brands and unknown monograms), and can be flipped
  globally to `"monochrome"` via that single constant. Domain/chrome
  `lucide-react` icons stay monochrome `currentColor` so semantic `StatusIcon`
  colours (`good` green, `warn` amber, `bad` red) stay unmistakable. No glowing
  badges, no drop shadows, no decorative edge stripes.
- **Dark & light verified:** Every mark must be crisp and legible at `14px` and
  `16px` in both Obsidian Dark (`#10120f`) and Warm Stone Light (`#f5f5f4`).
- **Offline CSP & budget:** 100% inline static JSX `<svg>` paths (zero network
  requests, zero `<img>` external URLs, zero inline `<style>` tags). Total
  incremental bundle cost `<= 8 KiB` brotli.
- **Asset hygiene:** Use clean, accurate, legally compliant inline SVG marks
  (Simple Icons CC0 / LobeHub Icons MIT / clean geometric marks) with clear
  attribution in source comments.

## Explicit Non-Goals

- Animated spinning logos or glowing sticker badges.
- External favicon/avatar fetching over HTTP.
- Renaming internal API identifiers (`claude`, `codex`, `agy`, `gemini`,
  `mlflow`, etc.).

## Verification plan

- Unit tests (`BrandMark.test.tsx`) covering alias resolution (`agy` /
  `antigravity`, `kiro-cli` / `kiro`, `Darwin` / `macos`), open-set monogram
  fallback, `aria-hidden` accessibility contract, and zero external URLs.
- Playwright visual assertions + `1440×900` dark & light screenshot review
  across Overview, Workers, Tracing, Decisions, Method, and Machines (attached
  as a GitHub Pull Request Artifact).
- `ui_bundle` test confirms bundle stays well under `650 KiB` brotli and
  strict offline CSP remains intact.
