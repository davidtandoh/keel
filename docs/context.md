# Keel guide for a new checkout

Keel provides fleet oversight across Projects, Workers, Method, Tracing, Security, and System Health. Machine readiness (`keel governor`) supplies the load-bearing proof under load: new work must fit the available resources.


Keel helps a developer run and inspect engineering work, starting with one
machine. The developer's existing assistant can set it up. Rust owns policy,
resource limits and evidence. A project can choose its delivery process while
sharing machines with other projects. Start here even if the parent repository
and original design sessions are unavailable.

## Finding project context

In a standalone checkout or any harness, start with the Git remote, current
branch and [local instructions](../AGENTS.md). Follow the repository's hub
link for shared decisions when available. Personal Agent Kit (PAK) users can
resume from shared Agent Vault notes. Verify them against the checkout.

Keel needs no Firstmate registration. Use Firstmate only if the owner
explicitly requests it for parallel execution. [Spec 02](specs/02-orchestration-and-stage-pipeline.md)
describes dispatch, orchestration patterns and pipeline gates. Check an
external coordinator separately before relying on its handoff.

## Compare models and optional components

Use [spec 07](specs/07-isolated-method-experiments.md) to plan a change
to one optional component. To compare two model revisions or setups,
run `keel benchmark plan` and `keel benchmark score` with the
[worked example](model-benchmark-example.md). [Spec 14](specs/14-model-benchmarks.md)
covers offline planning and scoring. No trial runs when a session starts.

## Check a knowledge-base proposal

In the Personal Agent Kit (PAK) capture skill, run
`python3 scripts/kb_queue.py status --write`. Run `keel method --json`
or refresh Studio and open **Method → Skills → PAK proposals**. Check the
timestamp before relying on the counts. A matching copy means the content
agrees with the configured exchange. Approval applies to the local inbox.
Use PAK for review or transfer. Keel only reads the [status snapshot](specs/12-kb-proposals.md).

## Someone asks “Set up Keel on this machine”

Use [keel-setup](../skills/keel-setup/SKILL.md). A new machine can start
without a fleet file, remote worker, supervisor or tracing service.

1. Check `keel --version`. For a source checkout use the
   [build instructions](../README.md#build-and-run).
2. For discovery, preview `keel onboard init --rung 1 --workspace . --output fleet.yaml --dry-run --json`
   from the workspace you want to inspect. Check the local budget, detected
   tools and project list. A suggested factory still needs review.
3. If the developer needs knowledge scaffolding or harness registration
   guidance, use the profile workflow in the skill instead. These are
   alternative plans. Choose one before writing the same output.
4. Review the destination and changes with the developer. Stop on an
   unexpected path, existing manifest or missing approval. After approval,
   remove `--dry-run` if present and add `--apply`. Check the receipt and run
   `keel doctor --config fleet.yaml --json`. Report unresolved warnings.
5. Verify the chosen harness can call `keel_doctor` after registration.
   Open `keel ui --config fleet.yaml` locally. Add workers only when requested.

The [onboarding test](../tests/v4_onboard_worktree.rs) covers preview, write,
validation and overwrite refusal. [Profile tests](../tests/onboard_tracing.rs)
cover the other path. Neither establishes a successful first run by an
unfamiliar developer with a live assistant.

## Which AI interface applies?

| Request | Entry point | Authority |
|---|---|---|
| Set up a machine | [Setup skill](../skills/keel-setup/SKILL.md) and [onboarding](../src/onboard.rs) | Preview through the command line. The operator approves writes. |
| Compare a handoff offline | [Fleet comparison](fleet-compare.md) | Read only two supplied files. No live check or write authority. |
| Read, propose, or run guarded actions | [Model Context Protocol (MCP) tools](../src/mcp.rs) | Use `tools/list` (23 tools across Read, Propose, and Act bands). Read tools inspect fleet state; Propose tools store pending proposals with zero auto-apply; Act tools enforce Spec 39 tiers, dry-run defaults, readiness gates, and single-use grants. |
| Improve this installation | [Advisor skill](../skills/keel-advisor/SKILL.md) and [evidence builder](../src/advise.rs) | Keel ranks observations locally. The agent proposes changes for review. |
| Speak to the operator | [Voice broker](../src/voice.rs) and [confirmation tests](../tests/v3_fleet_sync_front_door_voice.rs) | Optional. Speech cannot approve a consequential action. |

The [tool reference](cli-reference.md#model-context-protocol-mcp) lists each
operation and its permissions. The action catalog is read-only. Planning
saves a grant, and applying a change consumes it.
Earlier designs mention `keel_probe`, `keel_plan` and `keel_kb_query`; they are
absent from this registry. Never infer an unlisted tool from a design example.

## Which parts can change?

| Question | Current boundary | What to verify |
|---|---|---|
| Can projects use different accounts and repositories? | [Factories](../src/factory.rs) scope work. The host governor remains shared. | [Factory tests](../tests/v4_factories.rs). A full host stays full across projects. |
| Can I replace the engineering method? | [Pipeline presets](../src/pipeline.rs) describe stages, orchestration patterns and typed gates. | [Pattern and gate tests](../tests/orchestration_pipeline.rs) cover parts of execution. A selected preset alone proves no stage ran. |
| Did a worker actually start? | [Dispatch](../src/dispatch.rs) verifies the task envelope. [Loop execution](../src/loop_runner.rs) runs explicit commands. | Distinguish admission from a lease, launch and verified result. See [delivery gaps](specs/05-studio-and-delivery.md). |
| Can I replace the terminal? | [Session backends](../src/session_backend.rs) include Herdr, Rex, tmux and no backend. | [Adapter tests](../tests/session_backend.rs). Watch starts read-only. Confirm each backend's capabilities before offering input. |
| Does skill usage establish benefit? | [Method](../src/method.rs) reports observations. [Telemetry tests](../tests/catalog_telemetry_ci.rs) cover missing and stale sources. | Check source coverage and [paired evaluations](specs/06-skill-evidence-and-public-release.md) before recommending retirement. |

These interfaces support different degrees of substitution. A built-in Rust
adapter does not establish a runtime plugin API. The optional supervisor,
session service and terminal backend have separate responsibilities.

## Changing Studio or picking the next task

Start with [frontend ownership](../ui-src/README.md) and the
[visual guide](design.md). The [spec index](specs/README.md) links the
acceptance work. The first four specs preserve design intent. Specs 05 and
06 track delivery, evaluation and release proposals.
[Spec 07](specs/07-isolated-method-experiments.md) covers [offline planning](method-impact.md#preview-a-paired-experiment). [Spec 41](specs/41-paired-ablation-and-benchmark-runner.md) covers isolated execution with explicit approval.
[Spec 08](specs/08-design-records.md) covers design records before implementation. Before claiming an
integration works, name the revision, environment and observation. A simulated
browser response cannot establish live session control.

For a clean-context check, open only this checkout and ask a new agent to
preview a one-machine setup without writes, identify the source of Studio,
and explain whether an admitted task ran. Check its answers against the
onboarding test, UI build instructions and launch evidence above. Stop if
the answer requires private settings, a previous transcript or a guessed tool.

## Checking the decision log

From a repository root run `keel context audit --repo . --json`.
Use the owner repository for a nested package. If the checkout has no
decision log, follow its hub pointer manually. The command never follows a
pointer to another checkout. It reads no network service or personal index.

The audit checks one top-level `adr/` or `docs/adr/` directory.
Use a local Markdown index named `README.md` with direct links such as
`[choice](0001-choice.md)` or `[choice](ADR-0001-choice.md)`.
The audit checks duplicate numbers, links with missing records, records
absent from the index, and nonempty status, rationale and decision sections.
It checks duplicate hub lines in the first readable instruction file.
It accepts up to 128 directory entries and 128 KiB per document.
The report contains filenames and finding types. It omits record bodies.

Exit 0 means the structural checks passed. Exit 2 with a findings report
means review the listed gaps. Handle command errors separately. The audit
does not validate approval, interpret prose, or detect a decision nobody
recorded. A review should ask what alternative was rejected and what new
evidence could justify reversing that choice.


## Reading memory diagnostics

Use `keel decisions` for local decision records and bounded fleet pressure
coverage. The diagnostic read omits live account and coordinator enrichment.
Studio adds operator alerts from fresh Accounts, Coordinators and Quota
snapshots for the same manifest. Missing snapshots appear as incomplete
evidence. To collect live evidence explicitly from the terminal, use
`keel decisions --operator-evidence` or `keel advise --operator-evidence`.
Those operator modes are separate from the provider-free diagnostic budget.
Use `keel inspect --full` for the longer operator audit. MCP Doctor checks
local prerequisites and validates the manifest without probing peer hosts.

A host can answer the probe without returning swap or pressure measurements.
Check coverage before relying on decision totals. A partial process sample
may show individual holders. Only a complete sample supplies a process swap
total. Tmpfs inspection reports candidate directories and coverage. It does
not establish inactivity or reclaimability.

The diagnostic MCP tools return allowlisted summaries. Session list, search
and read are separate interfaces with their own redaction rules.
