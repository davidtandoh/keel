# 34 · Coding-agent tracing, Skill Health, and Retro showcase + GIFs

Status — Implemented

The README, install skill and walkthroughs shipped under ADR-0035.
This status covers the Keel tree. Verify the product site separately.

## Problem

`keel/README.md` and the public `/keel` landing page emphasize quotas, live workers, and memory pressure recovery while burying coding-agent tracing analytics, trajectory loop detection, skill health, and the `Retro` eval ratchet.

## Requirements

### 1. Public-Safe Studio GIFs (`keel/docs/assets/`)

- Produce two palette-optimized screen-to-screen GIFs (`<= 2.5 MiB` each) from compiled Wave 3 Studio using strictly synthetic hosts (`macbook-pro`, `mac-mini`, `linux-box`), synthetic alternating-loop traces, and synthetic skill attribution:
  - `keel/docs/assets/flows-tracing-retro.gif`: Trace Analytics strip → alternating `edit -> cargo test` loop Trace Story → 1-click **Pin to Eval** → 3-mode Tracing Backend picker (`Local` / `Keel Hub` / `Langfuse` / `Phoenix` / `MLflow`).
  - `keel/docs/assets/method-skill-health.gif`: Skill Health heatmap → clicking a `Review Needed` skill → attributed failing traces → Retro Ratchet ledger & paired comparison.

### 2. README, SKILL.md & Interactive Product Site (`keel/README.md`, `keel/SKILL.md`, `/keel`)

- Elevate **Coding-Agent Trace Analytics**, **Skill Health**, **Retro**, and **Pluggable Tracing Backends** (`local`, `keel-hub`, `langfuse`, `phoenix`, `mlflow`, `otlp`) in `keel/README.md` (embedding both new GIFs) and update `keel/SKILL.md` for `keel retro` and `keel tracing bootstrap`.
- Update the owner product site `/keel` interactive preview to highlight Traces & Retro, Skill Health attribution, and pluggable backend setup alongside the live `keel report --share` showcase.

## Verification

- Both new GIFs exist under `keel/docs/assets/`, decode cleanly via `ffprobe`, and are `<= 2621440` bytes each.
- `python3 -B keel/tests/test_standalone_links.py`, `cargo test --locked public_tree`, and `personal_site` build/checks pass.
