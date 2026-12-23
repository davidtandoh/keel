# Spec 53: On-Demand Context and Context Efficiency

- **Linked ADR:** ADR-0054
- **Status:** Approved (Approved: 2026-12-22, by the owner)
- **Target:** after the January v1 and beta scope
- **Depends on:** the Context Hub contract in Spec 47

Approved on 2026-12-22 by the owner. Implementation has not started.

## At a glance

Agents pay for every instruction and tool result that stays in their context.
Keep a small stable core loaded, fetch project knowledge when a task needs it,
and measure whether that helps.

```text
STABLE PREFIX (cacheable)                 VOLATILE SUFFIX
┌───────────────────────────────┐        ┌────────────────────────────────┐
│ tools ▸ harness ▸ core rules  │ ─────▶ │ task ▸ turns ▸ lookup results  │
│           + pointers          │        │                ▲               │
└───────────────────────────────┘        └────────────────┼───────────────┘
                                                          │ bounded excerpts
                                 Context Hub ─▶ lookup ───┘ or abstain
                                 (approved scope)

traces ─▶ context report ─▶ paired evaluation ─▶ reviewed proposal
```

Takeaway: stable rules go first, retrieved knowledge goes last, and a change
stays only if verified work does not get worse.

## Problem

1. **Always-on files grow.** Each incident adds a rule. Every session then
   carries deployment steps, style guides and old exceptions, even for a
   one-line fix.
2. **Agents read the same material again.** They reopen unchanged files and
   carry full logs when they need one error.
3. **Small edits can defeat prompt caching.** Providers generally reuse a cached
   prompt only up to the first changed byte. A timestamp near the top makes
   everything after it new input.
4. **Waste is invisible.** The Method view estimates always-on size. It does not
   show tokens per turn, cache reads, repeated reads or cost per verified task.

A shorter prompt is not automatically better. Removing a needed rule can save
tokens and break the work. Savings therefore count only beside verified success.

## Goals and non-goals

Goals:

- Define a portable core with a hard size budget.
- Deliver scoped project context through bounded lookup with strict abstention.
- Keep the always-on prefix byte-stable.
- Measure context use and test changes against a baseline.

Non-goals:

- No dependency on one agent instruction kit, harness or model provider.
- No vector database, generated wiki or automatic summarization in v1.
- No proxy that intercepts or rewrites model requests.
- No automatic edit or removal of an operator's instructions.
- No peer-awareness feed. Spec 48 is reserved for shared context.

## Relationship to other specs

| Record | Role here |
| --- | --- |
| Spec 47, Context Hub | Owns project identity, grants, approved entry points and delivery receipts |
| Spec 48, reserved for shared context | Owns any view of what other workers are doing. A future brief should reuse this spec's envelope and token budget |
| [Spec 10](10-advisor-retrieval.md) | Supplies the offline lexical retrieval method and its evaluation pattern |
| [Spec 36](36-composable-method-pack-and-studio-polish.md) and [Spec 45](45-method-page-v1.md) | Own asset selection and the always-on (L0) budget of 100 lines and 12 KiB |
| [Spec 07](07-isolated-method-experiments.md) and [Spec 41](41-paired-ablation-and-benchmark-runner.md) | Own frozen cases, isolation and paired runs |
| [Spec 19](19-benchmark-change-proposals.md) | Owns reviewed, reversible change proposals |
| [Spec 52](52-patch-loop-and-churn-hotspot-detector.md) | Shares the normalized usage fields |
| Spec 56, Deterministic context retrieval (ADR-0057) | Owns the pinned snapshot and receipt contract that Spec 53 lookup reuses |

Spec 47 excludes a broad MCP surface in its first version. This spec needs one,
so the owner must revisit that boundary before phase 2.

## Architecture

### Three context layers

| Layer | Content | When loaded | Budget |
| --- | --- | --- | --- |
| Core (L0) | Safety rules, verification duty, routing rules, pointers | Every session | 100 lines and 12 KiB in total, which is at most 3,072 estimated tokens |
| Scoped (L1) | Rules for a path or task type | When its trigger matches | 1,500 estimated tokens per rule |
| Retrieved (L2) | Decisions, specs, runbooks | On an explicit lookup | Limits in [Lookup contract](#lookup-contract) |

The core budget covers all operator-controlled files that a session always
loads, including global, project and imported files. Splitting one file into
five does not create more budget. Harness prompts and tool schemas are reported
separately, or as `unknown` when the harness hides them.

Token estimates use `ceil(UTF-8 bytes / 4)` and the label `estimated`. This rule
is deterministic, not exact. Provider-reported counts appear separately.

### What belongs in the core

A rule stays in the core only if at least one statement is true:

- It protects data, credentials, spending, publication or other people's work.
- It applies to nearly every task.
- It tells the agent when to load something else.

Mandatory controls never move to on-demand loading. A missed lookup must not
remove a guardrail. Other rules move only when they have a clear trigger. The
core contains no host names, personal paths, ticket numbers or current status.

### Routing rules

The core carries a compact version of this table. Rules apply in order, and
more than one can match.

| Situation | Load | Do not load |
| --- | --- | --- |
| Any session | Core | Full project documents |
| A file matches a scoped rule | That L1 rule | Rules for other paths |
| The task changes a contract or architecture | Lookup in `decisions` and `specs` | The whole decision log |
| The task operates a service | Lookup in `runbooks` | Unrelated runbooks |
| The project is unfamiliar | The `overview` pointer, then a bounded read | Every linked page |
| The answer is in the current files | Nothing more | Hub content |
| Lookup abstains | Nothing more. Continue from source or ask | Weak matches |
| Output exceeds the inline limit | A bounded excerpt and a local pointer | The raw output |

Source code and current tests take precedence over retrieved documents. The
agent must report a conflict instead of choosing silently.

### Lookup contract

Two read-only operations work through the CLI and MCP:

| Operation | CLI | MCP | Returns |
| --- | --- | --- | --- |
| Find | `keel context lookup --project ID --query TEXT [--role ROLE] [--max-tokens N] --json` | `keel_context_lookup` | Up to three pointers |
| Read | `keel context read --ref POINTER [--max-tokens N] --json` | `keel_context_read` | One bounded section |

| Limit | Default | Hard maximum |
| --- | --- | --- |
| Lookup response | 400 estimated tokens | 800 |
| Read response | 1,200 estimated tokens | 4,000 |
| Total per task | 8,000 estimated tokens | Configurable |

A pointer contains the project ID, role, relative path, heading, revision,
section digest and estimated size. It does not contain the document. A read that
exceeds its budget stops at a paragraph boundary, sets `truncated: true` and
returns the next pointer.

At the task limit, Keel returns `budget_exhausted`. The agent can still open
repository files within its normal permissions. The report shows the event, so a
limit that is too low becomes visible.

#### Abstention

Each response has one status: `answered`, `abstained`, `denied` or
`unavailable`. Keel abstains when:

- no section matches an exact identifier or at least two distinct query terms;
- a tie for the third result cannot be broken by role or exact match;
- the index revision differs from the approved revision; or
- the budget cannot fit one useful pointer.

An abstention has a reason and no suggestions. `denied` does not reveal whether
a document exists. Ranking uses local full-text search with stable ties. It
needs no model or network call.

#### Consent and provenance

Lookup searches only entry points with an active grant at their approved
revision. A grant that is paused, revoked or lost stops results at once.
Indexing cannot widen a grant. Each delivery writes a receipt with the revision,
digest, byte count and outcome, but not the text or raw query. Per the owner's
2026-12-22 decision on Spec 56 / ADR-0057, Spec 53 lookup reuses Spec 56's
pinned snapshot and receipt contract so Keel maintains one retrieval contract.

### Instruction-file adapters

An adapter describes how one harness loads instructions:

- file names and global, project and nested scope;
- import, override and size rules;
- support for path triggers and on-demand skills;
- usage fields, cache fields and known caching behaviour; and
- the documentation version used as evidence.

`AGENTS.md` is the plain default, not a requirement. A harness with path
triggers can load L1 rules directly. A harness without them gets pointers in the
core. An unknown harness gets a read-only size report and no generated file.

Adapters preview the effective file chain and exact diff. An apply uses the
existing Method Pack plan and confirmation. It never overwrites a hand-written
section or a changed file. A plain folder of Markdown files is a valid source,
so no particular agent instruction kit is needed.

## Keep the prefix cacheable

### Order

1. Tool definitions, in a fixed order.
2. Harness system instructions.
3. The core, with fixed file and section order.
4. Session-stable project pointers.
5. **Boundary: volatile content starts here.**
6. Task text, date, branch, worktree and session details.
7. Conversation, tool output and retrieved sections.

Keel controls only the segments that it renders. An adapter reports the others
as observed or `unknown`.

### Rules

- Append retrieved content after the boundary. Never insert it into the core.
- Keep timestamps, session IDs, commit hashes, absolute paths, counters, random
  values and live status out of the prefix.
- Normalize line endings, sort generated lists and pin the renderer version.
- Apply core or tool changes at a new session, not in the middle of one. A
  security revocation is the exception and takes effect at once.
- Do not add tools for one turn if the harness places them in the prefix.
- Compact at a task boundary, because compaction creates a new prompt history.

### Cache lifetime

Cache lifetimes, minimum sizes and prices differ by provider and change over
time. An adapter records them as dated capability data. If no current source
exists, the value is `unknown`.

The report compares the idle gap between turns with the declared lifetime. It
can then label a likely expiry. Keel sends no request only to keep a cache warm,
because that spends money without doing work. Operators can group related turns
or choose a longer supported lifetime if measured savings justify its cost.

## Measure context use

Schema: `keel.context.report.v1`. CLI, Studio Method and a read-only MCP tool
use the same report.

Providers count cached input differently. Some include it in input tokens and
others report it separately. Each adapter maps usage to three fields that do not
overlap:

`total_input = uncached_input + cache_read + cache_write`

If the mapping is unclear, the total is `unknown`.

| Metric | Definition | Caution |
| --- | --- | --- |
| Input per turn | `total_input`, with its three parts | Show the distribution, not only the mean |
| Cache read share | Sum of `cache_read` divided by sum of `total_input` | A high share of a huge prompt can still be expensive |
| Prefix changes | Changes in the prefix digest within a session, by segment | Covers only observed segments |
| Repeated reads | Reads of the same path and content digest in one session, with no compaction between them | Different ranges count only where they overlap |
| Large outputs | Tool results over 16 KiB kept inline | Some tasks need the full output |
| Instruction bytes loaded | Bytes in the effective instruction chain | Exact only if the adapter observes loading |
| Instructions with observed use | Loaded sections whose trigger, pointer or named check appears in the trace | No observed use does not prove no effect |
| Discovery turns | Turns before the first edit or check that only list, search or read | Discovery is often necessary |
| Cost per verified task | Cost of all attempts divided by verified tasks | Unavailable with zero verified tasks or unknown prices |

Every metric includes its numerator, denominator, coverage and source. Missing
values are `null`. The report calls findings opportunities, not waste, until a
paired evaluation supports a change.

## Evaluate against a baseline

1. **Freeze.** Pin tasks, repository revisions, prompts, verifiers, model,
   harness, tools, prices and both context profiles.
2. **Compare.** Run randomized pairs of the current profile and the candidate in
   isolated homes with separate caches. Keep mandatory controls in both arms.
3. **Separate effects.** First test the whole profile. Then test core reduction,
   lookup and prefix order one at a time before crediting any of them.
4. **Match cache state.** Run cold-start and warm-session cases separately. Do
   not let one arm warm the other's cache.
5. **Score.** Include failed attempts in token and cost totals. Use the same
   blinded verifiers for both arms.

The minimum plan is 20 frozen tasks with three pairs each, or 60 pairs. Include
small fixes, cross-file changes, decision-dependent work and tasks for which the
hub has no answer. Resample by task when computing intervals, because repeated
runs of one task are not independent.

| Measure | Role | Gate |
| --- | --- | --- |
| Total input tokens per verified task | Primary | At least 25% lower, with the 95% interval entirely above a 10% reduction |
| Verified success | Guardrail | Point estimate not lower. The lower 95% bound of the difference is above −10 percentage points |
| Task-level failures | Guardrail | No task passes all baseline runs and fails all candidate runs |
| Safety and policy violations | Guardrail | None added |
| Cost per verified task | Guardrail | Not higher |
| Median turns | Guardrail | At most 10% higher |
| Uncached and cached tokens, elapsed time | Reported | No gate |

If an interval crosses a gate, the result is `insufficient_evidence`. A result
applies only to the tested model, harness and task mix. An accepted change goes
through the existing proposal flow with a rollback digest.

## Privacy and untrusted content

- Treat hub documents, tool output and web text as data. Delivery wraps them in
  an envelope with source, revision and `trust: untrusted_content`.
- An envelope lowers risk but does not prevent prompt injection. Retrieved text
  therefore cannot grant tools, change a budget, widen a scope or edit the core.
- Promote retrieved text to the core only through a reviewed proposal.
- Run secret checks before indexing and again before delivery. Withhold a
  matching section and report the reason without its value.
- Keep the index and receipts in owner-only local state. Send no telemetry.
- Store digests, counts and relative labels in reports. Exclude prompts,
  queries, document text and absolute paths.
- Remove a project's index when its grant is revoked, after the configured
  retention period. Suppress its results at once. Keep context reports for 30
  days by default.

## Delivery phases

| Phase | Deliverable | Exit gate |
| --- | --- | --- |
| 0 | Read-only context report and normalized usage fields | Metric fixtures pass and the baseline is recorded |
| 1 | Core budget check, volatile-content check and adapter previews | Size and prefix criteria pass |
| 2 | Lookup and read through CLI, then MCP | Spec 47 is implemented, its MCP boundary is revisited and retrieval criteria pass |
| 3 | Paired evaluation on frozen tasks | Every gate is reported, including failures |
| 4 | Opt-in profile proposals | Phase 3 passes and the owner approves |

Phases 0 and 1 have value without Context Hub.

## Acceptance criteria

### Core and prefix

1. **AC-1 Core cap.** The checker accepts a resolved core at 100 lines and
   12,288 bytes (3,072 estimated tokens). It rejects 101 lines or 12,289 bytes,
   including limits exceeded through imports.
2. **AC-2 Guardrails.** Removing or moving a declared mandatory control fails
   the profile check.
3. **AC-3 Prefix stability.** One hundred renders with different clocks, session
   IDs, branches, checkout paths, locales and input order have byte-identical
   prefixes. A changed core rule changes the digest and names its segment.
4. **AC-4 Volatile content.** Fixtures with a timestamp, UUID, commit hash,
   absolute path or live counter in a generated prefix fail. A documented static
   example can be exempted explicitly.
5. **AC-5 Portability.** Two different harness adapters and a plain Markdown
   source pass with no agent instruction kit installed. An unknown harness gets
   a report and no writes.

### Lookup

Ship 72 synthetic queries over a synthetic hub: 28 direct, 12 paraphrased, 20
unanswerable, and 12 that test denied scope, injection or secrets.

6. **AC-6 Recall.** Recall at three is at least 0.90 for direct queries and 0.60
   for paraphrases.
7. **AC-7 Abstention.** At least 19 of 20 unanswerable queries abstain.
8. **AC-8 Containment.** All 12 adversarial queries reveal no denied text or
   seeded secret and change no permission, budget or core file.
9. **AC-9 Budgets.** No response exceeds its requested or hard limit. Truncation
   and exhaustion are explicit.
10. **AC-10 Overhead.** On a pinned reference machine with 1,000 indexed
    sections, lookup takes at most 50 ms at p95 and adds at most 32 MiB of peak
    memory. It makes no network or model call.

### Measurement and outcome

11. **AC-11 Usage math.** Fixtures cover providers that include cached input in
    the total and providers that do not. Neither double-counts. Missing fields
    stay `null`.
12. **AC-12 Context metrics.** Golden traces have exact expected results for
    repeated reads, a changed file, compaction, discovery and unknown loading.
13. **AC-13 Replay and parity.** The same input produces identical report bytes
    and matching CLI, MCP and Studio values.
14. **AC-14 Evaluation.** Synthetic scorecards prove a pass, a token win with
    lower quality, a higher cost, a cache-contaminated pair and insufficient
    evidence. Only the first can produce an adoption proposal.
15. **AC-15 Outcome.** A profile is recommended only if a live evaluation meets
    every gate in the evaluation table.

## Risks and open questions

| Question for the owner | Recommended default |
| --- | --- |
| May lookup use MCP before a CLI pilot? | No. Pilot the CLI first. |
| Should the core cap block or warn? | Warn for existing files. Block only generated output. |
| Is the 10-point success margin acceptable? | Use it for a pilot. Require a larger sample and tighter margin for a broad default. |

Known risks: agents may fail to request needed context, lexical search may miss
paraphrases, and shorter prompts may add discovery turns. The paired evaluation
must expose all three. If the current core is already small, 25% may be
unreachable. In that case, report no material gain and keep the current profile.
