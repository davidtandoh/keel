# Spec 02: Composable Orchestration Patterns and Declarative AI-DLC Pipelines

- **Status:** Implemented
- **Date:** 2026-12-05
- **Decision records:** ADR-0007 (extends ADR-0005)
- **Terms:** `Task envelope`, `Orchestration pattern`, `Stage pipeline`

---

## 1. Problem and Goals

Currently:

1. Firstmate and Keel run side-by-side without a shared dispatch boundary, so
   orchestrator-launched workers can bypass Keel's hardware governor (`RED`),
   quota floors, CI allowance preemption, and Worker View tracking.
2. `ai_dlc.mechanism` (`keel-native`, `kunchen-axi`, `aws-aidlc`,
   `anthropic-harness`, `google-spec`, `poteto`, `custom`) is metadata-only and
   not executed by `keel loop`.
3. Passing paraphrased prompts through coordinator agents incurs the
   *middle-manager tax* (lossy spec drift and wasted coordination turns).

This specification turns Keel into a **single deterministic execution spine**
supporting:

- One shared `keel dispatch` boundary used by Firstmate, CLI, and `keel ui`;
- **Verbatim Task Envelopes** (Pattern 6) pinned by file path and SHA-256 digest;
- All **7 research-backed orchestration patterns** (`g.dev/ai/patterns`) as
  composable Sans-I/O reducer primitives; and
- One generic declarative **`StagePipeline`** engine where methodologies ship as
  YAML presets pairing orchestration patterns with typed `command`,
  `project_verify`, `validation`, `artifact_review`, and `human_approval` gate
  adapters.

### Non-Goals

- Replacing Firstmate's human-facing Chief-of-Staff judgment or making Firstmate
  mandatory for single-laptop adopters (Firstmate remains opt-in).
- Hardcoding separate Rust state machines for individual AI-DLC methodologies.

---

## 2. Shared Dispatch Contract and Verbatim Task Envelopes

### 2.1 `keel dispatch` Boundary and Generic Harness Registry

All managed worker launches route through `keel dispatch`, accepting either a
JSON envelope or an **executable Markdown task file with YAML frontmatter**
(following the `MDFlow` single-file pattern):

```sh
keel dispatch tasks/slice-1a.md [--dry-run | --apply]
keel dispatch --envelope path/to/envelope.json [--dry-run | --apply]
```

Harnesses are declared in a **generic, config-driven `harnesses` registry** in
`fleet-v2.yaml` rather than hardcoded per tool, supporting `claude`, `codex`,
`agy` (Antigravity CLI, runnable inside `herdr`/`rex` with full browser
Takeover), `opencode`, `kiro`, `grok`, or any custom CLI:

```yaml
harnesses:
  agy:
    command: ["agy"]
    prompt_flag: "--prompt"
    resume_flag: "--resume"
    transcript_glob: "~/.gemini/antigravity-cli/brain/*/transcript.jsonl"
  opencode:
    command: ["opencode", "run"]
    provider: opencode-go
    resume_flag: "--continue"
```

The built-in Claude, Codex, Kiro, Antigravity, and Grok harnesses use their
corresponding quota providers. OpenCode and custom harnesses require a
`provider` set to a supported quota-axi identifier. Dispatch blocks with
`unknown_provider` when that mapping is missing or unsupported.

Before creating a worktree or spawning a `session_backend` pane, `keel dispatch`
runs the full admission chain deterministically:

1. **Hardware Governor:** Rejects on `RED` or active worker cap exceeded.
2. **Quota Floor:** Fails closed on missing, stale, or below-floor quota windows
   for the target project's allowed providers.
3. **CI Allowance Preemption:** Applies `ci_budget` priority rules (`P2`/`P3`
   preempted when CI posture is `RED`).
4. **Worktree Lease:** Acquires an atomic `keel worktree` lease for the lane.
5. **Session Launch:** Spawns the worker inside the host's configured
   `session_backend` (`herdr` default) and registers its `worker_id` for Studio
   Worker View.

Firstmate integrates via a thin adapter that calls `keel dispatch --json` rather
than spawning raw processes directly.

### 2.2 Verbatim Task Envelope Schema (Pattern 6)

```json
{
  "schema_version": 1,
  "envelope_id": "env-20261205-001",
  "repo": "path/to/repo",
  "spec_path": "keel/docs/specs/01-studio-ui-and-worker-glass.md",
  "spec_sha256": "<64-hex>",
  "acceptance_criteria": [
    "All conformance tests pass via cargo test --locked",
    "Zero console errors in Playwright visual check"
  ],
  "write_scope": ["keel/ui-src/**", "keel/src/ui.rs"],
  "preservation_globs": [".keel/**", "keel/AGENTS.md"],
  "priority": "P1",
  "pattern": "builder_verifier",
  "origin": "firstmate | cli | ui"
}
```

- **Path resolution:** Relative `repo` paths start at the envelope file's
  directory. JSON `spec_path` paths start at the repository root. Markdown
  envelopes carry the spec in their body and reject the `spec_path` field.
- **Integrity check:** Before starting a worker and before verification, Keel
  re-hashes `spec_path` (or the executable Markdown body when dispatched as a
  single `.md` file with YAML frontmatter) and fails closed if tampered or
  missing.
- **No paraphrasing:** Workers receive `spec_path` and verbatim
  `acceptance_criteria` directly — orchestrators may attach bounded context
  links, never rewrite acceptance criteria.

---

## 3. The 7 Composable Orchestration Patterns

Modeled in Keel's pure Sans-I/O reducer (`step(state, event) -> (state, Vec<Effect>)`):

| Pattern | Config Key | Deterministic Behavior |
|---|---|---|
| 1. Separate Builder & Verifier | `builder_verifier` | Builder writes in isolated worktree; fresh read-only Verifier on opposite vendor evaluates diff against verbatim envelope. Fails closed if opposite vendor unavailable. |
| 2. Parallel Lanes | `parallel_lanes` | Splits disjoint `write_scope` lanes into separate atomic worktrees (`max_parallel_lanes` bounded); runs conflict pre-check before merge onto milestone branch. |
| 3. Best of N + Automated Evals | `best_of_n` | Launches `N` (`2 <= N <= 4`) isolated worktrees for the same envelope, runs deterministic eval command on each, ranks outputs, and surfaces side-by-side `@pierre/diffs` for winner selection. |
| 4. Council of Models | `model_council` | Queries `2..=3` distinct model vendors in read-only mode on an architectural or review prompt, records each independent output, and synthesizes a decision table without hidden consensus edits. |
| 5. Team of Specialist Reviewers | `specialist_reviewers` | Fans out read-only reviewers by role (`security`, `performance_memory`, `architecture`, `a11y`) against a single diff; aggregates findings into `.keel/evals/frozen-findings.jsonl` and requires every `High` finding dispositioned. |
| 6. Pass Instructions Verbatim | `verbatim_handoff` | Enforced structurally on every pattern via `TaskEnvelope` SHA-256 verification. |
| 7. Super Team Loop | `super_team` | Declaratively composes patterns across stages inside a `StagePipeline` (e.g., `model_council` → `parallel_lanes` → `specialist_reviewers` → `builder_verifier`). |

---

## 4. Generic Declarative `StagePipeline` Engine

### 4.1 Pipeline Schema

Instead of hardcoding methodology engines in Rust, `fleet-v2.yaml` (and
per-repo `.keel/pipeline.yaml`) resolves `ai_dlc.mechanism` to a `StagePipeline`:

```yaml
pipeline:
  name: review-gate
  max_stage_retries: 3
  stages:
    - id: spec
      pattern: model_council
      gate:
        type: human_approval
        artifact: spec.md
    - id: build
      pattern: parallel_lanes
      gate:
        type: project_verify
        timeout_secs: 600
    - id: review_board
      pattern: specialist_reviewers
      gate:
        type: artifact_review
        publish_html: true
        require_owner_signoff: true
    - id: ship
      pattern: builder_verifier
      gate:
        type: validation
        open_pr: true
        merge_authority: human_only
```

Keel uses the fleet pipeline when configured. Otherwise, it checks
`.keel/pipeline.yaml` in the repository and falls back to the embedded preset.
The selected pipeline name must match the requested mechanism. The `custom`
mechanism accepts any valid pipeline name and requires an override.

### 4.2 Built-In YAML Presets

Keel embeds built-in declarative presets for every declared mechanism:

- `keel-native` — `builder_verifier` + `project_verify` gate + milestone PR.
- `review-gate` — `parallel_lanes` / `builder_verifier` + `artifact_review`
  board + `validation` & PR gate.
- `aws-aidlc` — Inception (human spec checkpoint) → Construction (bounded bolt
  iterations with `project_verify` gate) → Operations (verification receipt).
- `anthropic-harness` — Initializer (`FEATURES.md` + progress ledger) →
  incremental `builder_verifier` loop with end-to-end verification gate.
- `google-spec` — Design doc → task breakdown → `specialist_reviewers` → PR.
- `standard` — Minimal 2-stage `builder_verifier` + repeated `project_verify`.
- `custom` — User-supplied `StagePipeline` YAML validated against `fleet-v2.json`.

### 4.3 Typed Gate Adapters

Every gate adapter implements one trait (`GateAdapter::evaluate`) emitting a
canonical JSON receipt into `.keel/events.jsonl`:

- `command`: bounded subprocess execution with PGID `-TERM`/`-KILL` timeout.
- `project_verify`: runs the factory's verify command. Without one, it detects
  a Make target or a single language manifest. It fails closed and asks for
  `verify_cmd` when it finds none or several.
- `validation`: invokes the operator's validation adapter and parses its
  structured pass/fail/PR-URL JSON output. `no_mistakes` still parses.
- `artifact_review`: publishes the stage HTML summary/diff artifact through the
  operator's review publisher (`lavish` still parses) and transitions the pipeline to `AwaitingHuman` until an
  owner annotation/approval receipt is recorded.
- `human_approval`: halts the pipeline in `AwaitingHuman`, posts a notification
  to configured channels (Studio UI badge / optional `front_door`), and resumes
  only on explicit operator approval receipt.

---

## 5. Performance, Memory, and Bounded-Buffer Budgets

| Surface / Hot Path | Latency Budget | Memory / Size Budget | Bound / Guard |
|---|---|---|---|
| Sans-I/O reducer `step()` | `< 2ms` p99 offline | `<= 8 MiB` state snapshot | Hard cap `max_stages <= 16`, `max_parallel_lanes <= 6`, `best_of_n <= 4` |
| Task envelope verification | `< 20ms` SHA-256 hash | Max spec file size `2 MiB` | Fail closed above cap; no unbounded prompt loading |
| `.keel/events.jsonl` ledger append & reload | `< 50ms` reload up to `5,000` events | `<= 16 MiB` parsed ledger | Atomic `state.json` snapshot compaction every `250` events |
| Gate subprocess capture (`command` / `no_mistakes`) | Policy-declared `timeout_secs` (default `600s`) | `MAX_OUTPUT = 256 KiB` stdout/stderr cap per stage | PGID escalation (`-TERM` → grace → `-KILL`), zero blind sleeps |

---

## 6. Verification and Conformance Gates

1. **Offline Sans-I/O Reducer Tests (`cargo test --locked`):**
   - Table-driven state-machine tests for all 7 patterns, circuit breaker
     (`3` retries → `AwaitingHuman`), and preservation-lock tamper rejection.
   - Schema validation verifying every built-in `ai_dlc` YAML preset validates
     cleanly against `schema/fleet-v2.json`.
   - Verbatim envelope tamper test (modifying `spec_path` invalidates dispatch).
2. **Dispatch Parity Conformance Tests:**
   - Verify `RED` governor, quota-floor violation, and `ci_budget` preemption
     produce identical structured rejections for `origin: firstmate`, `cli`,
     and `ui`.
3. **Gate Adapter Contract Tests:**
   - Offline fixture tests for `command`, `no_mistakes`, `lavish`, and
     `human_approval` adapters asserting canonical receipt fields and
     `human_only` merge enforcement.

---

## 7. Implementation Slices

1. **Slice 2A — `TaskEnvelope` & `keel dispatch`:** Schema, SHA-256 verification,
   unified admission chain, and JSON receipt output.
2. **Slice 2B — 7 Pattern Reducer Primitives:** Extend `loop_runner.rs` Sans-I/O
   reducer with `parallel_lanes`, `best_of_n`, `model_council`,
   `specialist_reviewers`, and `super_team`.
3. **Slice 2C — `StagePipeline` & Built-In Presets:** Declarative pipeline
   schema, built-in YAML presets, and `command` / `human_approval` gates.
4. **Slice 2D — `no-mistakes`, `Lavish`, & Firstmate Adapter:** Wire typed gate
   adapters and the thin Firstmate → `keel dispatch` shim in the Firstmate fork.
