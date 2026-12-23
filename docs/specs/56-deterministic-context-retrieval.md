# Spec 56: Deterministic Retrieval for Shared Agent Context Layers

- **Linked ADR:** ADR-0057
- **Status:** Approved (Approved: 2026-12-22, by the owner)
- **Target:** after the January v1 and beta scope
- **Depends on:** the Context Hub contract in Spec 47

Approved on 2026-12-22 by the owner. Implementation has not started.
Numeric limits are starting proposals, not measurements.

## At a glance

Two agents on one team can ask the same question and silently receive different
project context. This spec makes retrieval a pure function: the same query on
the same pinned snapshot returns the same bytes on every machine. Declared
outdated documents never appear beside their replacements. Ranking comes later,
as an optional supplement that cannot change the base slice.

```text
pin ──▶ snapshot ──▶ select ──▶ replace ──▶ order ──▶ budget ──▶ render ──▶ base slice
        (hashes)   (explicit)  (outdated)           (prefix)  (canonical)  + receipt
                                                       │
                                                       └─ omitted ──▶ later: ranked
                                                          chunks      supplement (optional)
```

Takeaway: if two slices differ, one named input differs. Keel can say which.

## Problem

A team shares decisions, specs and runbooks through a hub. Each member runs
their own agent on their own checkout. Consider this failure:

1. Agent A reads the current decision and uses the new queue contract.
2. Agent B has an older checkout, or its retriever drops that decision to fit a
   budget. Agent B uses the old contract.
3. Both agents report success. Neither reports what it did not see.
4. The conflict appears at integration. No record explains the difference.

Common causes are different revisions, uncommitted edits, file-system order,
index age, model-based ranking, changed tokenizers and silent truncation. A
wrong but identical slice is easy to reproduce and fix. A slice that differs per
agent is not.

**Boundary of the claim.** Determinism covers the bytes that Keel delivers. It
does not make model output deterministic, and it does not prove that the
selected documents are correct or sufficient.

## Prior art and evidence

Sources were checked on 2026-12-22. The arXiv papers are preprints. Their tests
use short facts, not project documents, so they motivate this design but do not
predict its effect. The pilot must measure that.

### Shared files are already addressed by path

Team context for coding agents is mainly versioned files, selected by folder or
glob.

| Convention | Documented selection rule |
| --- | --- |
| [AGENTS.md](https://agents.md/) | The nearest file in the directory tree takes precedence |
| [Claude Code memory](https://code.claude.com/docs/en/memory) | `CLAUDE.md` by directory; `.claude/rules/*.md` can be scoped by path globs |
| [Cursor rules](https://cursor.com/docs/context/rules) | `.cursor/rules/*.mdc` with globs; Team, then Project, then User precedence |
| [GitHub Copilot instructions](https://docs.github.com/en/copilot/how-tos/configure-custom-instructions/add-repository-instructions) | Repository-wide files, plus path-specific files with `applyTo` globs |
| [Agent Skills](https://agentskills.io/) | A named folder with `SKILL.md`. The agent chooses when to activate it from its description |

The last row is an exception: the address is fixed, but activation is a model
decision. This spec keeps the path-based part and removes the model decision from
the base layer.

### Addressable stores add search on top

| System | Relevant design | Use here |
| --- | --- | --- |
| [OpenViking](https://docs.openviking.ai/en/concepts/architecture) | `viking://` addresses with a separate vector index and optional reranking | Direct addressing is the base. Ranking is a separate layer |
| [Context Hub (`chub`)](https://github.com/andrewyng/context-hub) | Versioned Markdown fetched by ID. Agent notes are off by default and treated as untrusted | Hub text is untrusted. Agent notes never enter a slice |
| [ContextHub](https://github.com/The-AI-Framework-and-Data-Tech-Lab-HK/ContextHub) | `ctx://` addresses, pinned versions, then vector search with BM25 reranking | Pins protect consumers from upstream changes |
| [Beads](https://github.com/steveyegge/beads) | Shared task state in Dolt, a version-controlled SQL database with cell-level merge and hash IDs | Mutable task state needs a merge model. It stays outside slices |
| [Graphiti](https://github.com/getzep/graphiti), from Zep | Facts have validity windows and link to source episodes | Supersession and provenance are explicit data |

`chub` and ContextHub are unrelated to the Context Hub contract in Spec 47.

### Failure modes that shape the contract

| Evidence | Finding | Contract response |
| --- | --- | --- |
| [StaleBench](https://arxiv.org/abs/2611.19752) | Similarity alone cannot prefer the current version, because every version matches the entity in the query. Mem0, Graphiti, LangMem and a reimplemented ERASE each fail differently. Graphiti marks outdated facts, but its default search ignores the marks: current-at-rank-1 was 0.347 as installed and 0.833 with the marks applied | [Supersession links](#supersession) are applied during selection, not only stored |
| [When Retrieval Is Not Enough](https://arxiv.org/abs/2610.36308) | With equal evidence size, replacing one unrelated statement with an outdated one cut accuracy from 100% to 44.6% (Qwen2.5-7B) and to 87.8% (Qwen3-14B). For Qwen2.5-7B, increasing the evidence budget from 64 to 512 tokens cut accuracy from 45% to 32%, although the newest statement was always retrieved | Outdated and current documents never share a candidate set. The budget is bounded, and more text is not assumed to help |
| [Loading rules by agent](https://agentfriendlycode.com/guide/agents-md-monorepo) | The same files load differently. Codex reads from the project root to the working directory, up to 32 KiB combined by default. By default, Claude Code reads `AGENTS.md` only if no project `CLAUDE.md` applies | One [shared resolver](#one-resolver-for-every-harness) serves every harness |
| [Beyond Corrected Memory](https://arxiv.org/abs/2610.08101) | Identical stored records can accompany both compliant and violating runs | [Receipts](#4-receipts-and-provenance) are written for each request at execution time |

## Terms

| Term | Meaning |
| --- | --- |
| Pin | A portable record that names one exact snapshot. It grants no access. |
| Snapshot | The list of in-scope documents at one Git revision, with their Git blob IDs. |
| Chunk | A byte range of one document. It is the unit of selection and truncation. |
| Query | Explicit selectors plus a token budget. It contains no free text. |
| Candidate set | The chunks that remain after selection, supersession and the access check. |
| Superseded | Declared in the hub manifest as replaced by another document. |
| Slice | The rendered base bytes delivered to an agent. Every chunk in it is mandatory. |
| Supplement | Optional ranked chunks, delivered after the slice as a separate block. |
| Contract | The version number of every rule that can change the slice bytes. |
| Receipt | A local record of the inputs, hashes and outcome. It contains no document text. |

## Relationship to other specs

| Record | Role here |
| --- | --- |
| Spec 47, Context Hub | Owns identity, grants, entry points and single-document delivery. This spec adds multi-document slices on top. |
| Spec 48, reserved for shared context | Owns live peer awareness. Its output is volatile and never enters a slice. |
| Spec 53, on-demand context | Owns the always-on core, lookup limits and evaluation. Its text search becomes the first candidate for the [ranking seam](#5-ranking-seam). |
| [Spec 10](10-advisor-retrieval.md) | Supplies the offline method for evaluating a ranker. |

This spec changes no Spec 47 rule. Hub members still have no document scope, so
the first version covers the hub repository only.

## 1. Pinned snapshot

1. A pin contains `version`, `projectId`, `revision` and `snapshotId`. The
   `revision` is a full commit ID, never a branch or tag.
2. Keel builds the snapshot from the manifest and the declared entry points at
   that commit. It reads raw Git objects, not the working tree. Line-ending
   conversion, checkout filters and uncommitted edits therefore have no effect.
3. The snapshot covers every declared entry point, not only the roles that the
   local operator approved. Operators with different grants still compute the
   same `snapshotId`.
4. Each document entry records its role, repository-relative path, byte count
   and Git blob ID. These values come from the Git tree listing, so Keel does not
   open a document that the operator has not approved. Keel resolves a symlinked
   entry point under the Spec 47 rules and skips symlinks inside a declared
   directory. It records the skipped paths.
5. `snapshotId` is the SHA-256 of the snapshot in canonical JSON
   ([RFC 8785](https://www.rfc-editor.org/rfc/rfc8785)). It covers the contract
   version, project, canonical repository, revision, entries, tags and
   supersession links. It excludes time, host, operator and local paths.
6. If a required object is missing locally, the outcome is `unavailable`. Keel
   does not fetch it or build a partial snapshot.
7. If the computed ID differs from the pin, the outcome is `snapshot_mismatch`
   and Keel delivers no content.

## 2. Query and selectors

A query is structured data. Selectors never call a model or the network.

| Field | Meaning | Order matters |
| --- | --- | --- |
| `paths` | Globs over repository-relative paths | Yes. An earlier pattern has higher priority |
| `scopes` | Entry-point roles: `overview`, `decisions`, `specs`, `runbooks` | No |
| `tags` | Names declared in the snapshot | No |
| `followLinks` | `0` or `1`. With `1`, add documents that a match links to directly | — |
| `maxTokens` | Budget for the whole slice | — |

1. Values inside one field combine with OR. Fields combine with AND. An omitted
   field does not filter. A query needs at least one of `paths`, `scopes` or
   `tags`.
2. Globs are case-sensitive and match raw path bytes. `*` and `?` do not cross
   `/`. `**` matches whole path segments. Keel rejects any other pattern syntax
   with `invalid_query`.
3. Tags live in the hub manifest under a namespaced `extensions` key. A tag maps
   to path globs. Tags are part of the snapshot and can only narrow a selection.
4. Link following uses the Spec 47 local-link rules and stops at one hop. The
   receipt lists targets outside the snapshot. Keel does not read them.
5. Keel makes defaults explicit, sorts and deduplicates the unordered fields, and
   writes canonical JSON. `queryId` is the SHA-256 of those bytes.
6. An unknown tag or scope is `invalid_query`. A valid query without a match is
   `no_match`. Keel never widens a selection to find something. It adds only
   requested one-hop links and declared replacements.

```yaml
# In context-hub.yaml. The key name is a proposal.
extensions:
  keel.context:
    tags:
      messaging: ["adr/*queue*.md", "docs/specs/messaging/**"]
    supersedes:
      # current document: documents that it replaces
      "adr/0007-queue.md": ["adr/0003-queue.md"]
```

```json
{"scopes": ["decisions", "specs"], "tags": ["messaging"], "followLinks": 0, "maxTokens": 4000}
```

### Supersession

An outdated document often matches the same selectors as its replacement. Keel
uses declared links to keep only the current one.

1. `supersedes` maps one current document to the documents that it replaces.
   Links use exact paths and are part of the snapshot. Keel does not infer them
   from dates, titles, status text or similarity.
2. Every path must be in the snapshot. A document can have only one direct
   replacement. A missing path, second replacement, self-link or cycle is
   `invalid_supersession`, and Keel creates no snapshot.
3. After selection, Keel replaces each superseded document with the last document
   in its chain. It then removes duplicates. The replacement enters the candidate
   set even if it does not match the selectors itself.
4. The replacement takes the best order position among its own match and the
   matches that it replaces. A direct match therefore stays direct.
5. If `followLinks` is `1`, Keel applies this rule before it follows links and
   again to the link targets. It does not follow links from a superseded document.
6. The receipt lists every replacement. No query option disables the rule. To
   read history, use Spec 47 single-document delivery or an older pin.

**Guarantee.** A candidate set never contains both ends of a declared chain.
The ranker receives the same filtered set, so it cannot restore an outdated document.

**Limit.** Links cover whole documents. Keel cannot detect an undeclared conflict
or an outdated paragraph. The hub owner must add the link in the commit that
replaces a document, and edit or split a document that is only partly outdated.

## 3. Order, budget and rendering

### Chunks and order

1. A Markdown document splits before each level 1 or level 2 `#` heading outside
   fenced code. Any other UTF-8 document is one chunk. A non-UTF-8 match is
   `not_utf8`.
2. A chunk is identified by path, byte range and SHA-256. Keel does not rewrite
   its text.
3. The base order compares these keys in turn:
   1. direct matches before linked documents, after supersession;
   2. position of the first matching `paths` pattern, or zero without one;
   3. path, compared as raw bytes; and
   4. starting byte.

Locale, file-system order, modification time and thread timing are not inputs.

### Budget

1. The size estimate is `ceil(UTF-8 bytes / 4)`, as in Spec 53. Keel labels it
   `estimated`. A provider tokenizer is not an input, because it varies by model
   and version.
2. The default is 4,000 estimated tokens. The hard maximum is 8,000. A larger
   request is `invalid_query`. Keel does not reduce it silently.
3. The budget covers rendered bytes, including chunk headers. Keel always
   charges a fixed 512 bytes for the slice header and truncation notice.
4. Keel adds whole chunks in order and stops at the first chunk that does not
   fit. It does not skip ahead to a smaller chunk. A larger budget therefore
   only appends chunks to the smaller result.
5. A truncated slice says so in its text and gives the number of omitted chunks.
   The receipt lists the omitted chunk IDs in order.
6. If the first chunk does not fit, the outcome is `budget_too_small` and the
   receipt gives the required size. No chunk is cut in the middle.

### Canonical slice

```text
keel.context.slice.v1 contract=1 snapshot=<id> query=<id>
trust=untrusted_content chunks=2 omitted=3
--- path="adr/0007-queue.md" range=0-1840 bytes=1840 sha256=<hash>
<1840 bytes, unchanged>
--- path="docs/specs/messaging/retry.md" range=512-1536 bytes=1024 sha256=<hash>
<1024 bytes, unchanged>
--- truncated omitted=3
```

1. Headers use UTF-8, LF line endings, fixed field order and JSON string escaping
   for paths. One LF follows each chunk.
2. Byte counts define chunk boundaries. Text that imitates a header cannot
   create a new chunk for a parser.
3. The slice contains no time, host, user, session, absolute path or freshness
   status. `sliceId` is the SHA-256 of the complete slice.
4. Any change to globbing, supersession, chunking, order, estimation or rendering increases the
   contract version. A binary that lacks the requested version returns
   `contract_unsupported`. It does not substitute another version.

### Access check

Grants belong to one operator, so filtering by grant would create the drift that
this spec prevents. Keel selects from the full snapshot first, by path, scope and
tag, and applies supersession. It then requires an active Spec 47 grant, at that
revision, for **every** matching document and replacement before it opens any of
them. Linked documents get the same check. Keel never opens a superseded document.
Otherwise the whole request is `denied`, with a reason but no paths. A secret
check follows the same rule: a finding withholds the whole slice. The same query
therefore returns the same slice or an explicit refusal, never a quiet subset.

### One resolver for every harness

1. Codex, Claude Code and Antigravity use the same Keel resolver and receive the
   same slice bytes. The harness name is not an input.
2. A harness adapter only delivers bytes and reports what it observed. It does
   not select, order, shorten or reformat a slice.
3. Each harness still loads its own instruction files under its own rules. Those
   files are outside the slice and its guarantee. A team must not use them as
   evidence that agents share context.

## 4. Receipts and provenance

Every request writes a receipt, including a refusal. The receipt separates
reproducible facts from local observations. Keel writes it when the request runs.
It does not reconstruct a receipt later from hub content, because the same stored
content can accompany different runs.

| Part | Fields |
| --- | --- |
| `result` (same for every teammate) | contract, project, repository, revision, `snapshotId`, canonical query, `queryId`, replacements (superseded path, current path), included chunks (path, blob ID, document SHA-256, range, chunk SHA-256), omitted chunk IDs, estimated tokens, `sliceId` |
| `supplement` (same for one ranking record) | ranking `off` or `on`, status, `rankingId`, supplement chunks, estimated tokens, `supplementId` |
| `observation` (local) | time, outcome, Keel version, session, turn and harness if known, pin source, freshness, injection status |

A refusal contains only the inputs and reason. It names no matching document.

**Delivery is not injection.** A harness can shorten or drop tool output after
Keel returns it. Injection status is `confirmed` only if an adapter observes the
same `sliceId` in the agent turn, `altered` if it observes other bytes, and
`unknown` otherwise. A supplement has its own injection status. Even `confirmed`
does not show that the agent used or followed the text.

Two operations use receipts:

- **Verify** resolves the recorded inputs again and compares `sliceId`, and
  `supplementId` if one exists. It needs a current grant for that revision. The
  result is `match`, `mismatch` or `not_reproducible` with a reason.
- **Diff** compares two receipts without reading documents. It names the first
  different input: contract, snapshot, query or ranking. It then lists changed
  document hashes and chunks. It reports `determinism_fault` if `sliceId` differs
  although contract, snapshot and query match, or if `supplementId` differs
  although `rankingId` also matches. That result is always a defect.

Receipts stay in owner-only local state with a size and age limit. Paths and tags
can be sensitive, so sharing a receipt is an explicit export.

## 5. Ranking seam

Ranking can help when a query matches more than the budget allows. It is an
optional second layer: it can add omitted chunks after the base slice. It must not
decide what is mandatory or allowed, or make replay depend on a live model.

```text
candidates ──▶ base order and budget ──▶ base slice (always the same bytes)
                         │
                         └─ omitted chunks ──▶ ranker (runs once) ──▶ ranking record
                                                                          │
                                 teammates and replays reuse it ──▶ supplement
```

Takeaway: turning ranking off removes the supplement and changes nothing else.

### Rules

1. **Base first.** Keel completes the base slice before a ranker runs. Every chunk
   in that slice is mandatory. A ranker MUST NOT remove, reorder, shorten or
   replace a base chunk. The slice bytes and `sliceId` are identical with ranking
   on, off or failed.
2. **Additive only.** The ranker receives the omitted chunks of the candidate set
   and an optional free-text question. It returns an ordered list of their IDs and
   can leave some out. It cannot add a document, change text, raise a budget or
   grant access. If no chunk was omitted, the status is `not_needed` and the ranker
   does not run.
3. **Validation.** A base chunk ID, unknown ID or duplicate ID is `ranking_invalid`.
   Keel then discards the whole ranked list.
4. **Separate budget.** The ranking request sets a supplement budget. It is not
   part of the query, so `queryId` does not change. The base and supplement budgets
   together cannot exceed 8,000 estimated tokens. Section 3 estimation, whole-chunk
   and stop rules apply to the ranked order.
5. **Separate block.** The supplement follows the slice. Its header names the
   `sliceId`, `rankingId` and untrusted status. It uses the chunk format from
   section 3. `supplementId` is the SHA-256 of its bytes.
6. **Logged.** The ranking record contains the snapshot and query IDs, `sliceId`,
   candidate digest, supplement budget, ranker name and version, model and
   configuration digests, question digest and ordered IDs. Its SHA-256 is
   `rankingId`.
7. **Replayed.** Replay reads the ranking record. It never runs the ranker again.
   Teammates get an identical supplement by sharing the pin, query and record.
8. **Visible failure.** If ranking fails, Keel still returns the unchanged base
   slice. The command output and receipt report `ranking_unavailable` or
   `ranking_invalid`. Keel never reports a failed run as ranking `off`.

The deterministic guarantee with ranking is therefore: the base slice never
depends on ranking, and the same snapshot, query **and ranking record** give the
same supplement. Two independent live rankings can differ, and their IDs show it.

### Switch and A/B evaluation

Ranking is `off` by default. An explicit setting for each request turns it on.
With `off`, Keel does not load or call a ranker. The receipt records the setting,
so an evaluation can group runs without guessing.

| Arm | Delivered context | Question answered |
| --- | --- | --- |
| A: base | Base slice | What is the baseline? |
| B: ranked | The same base slice plus a supplement | Does the ranked supplement help? |
| C: size control | Base slice with `maxTokens` equal to the total budget in arm B | Is the gain from ranking or only from more text? |

All arms use the same pin, selectors and tasks. Arm C extends arm A in base order,
because a larger budget only appends chunks. Report failed rankings as a separate
group within arm B. Do not drop them or count them in arm A.

**Entry gate.** Do not build a ranker until all of these are true:

- The base layer has run in a pilot on at least two machines for 14 days, with at
  least 1,000 verified replays and no `determinism_fault`.
- Labelled questions show that explicit selectors miss needed documents.
- An offline comparison, using the Spec 10 method, shows a gain that justifies
  the added latency and cost. It uses the three arms above. The baseline includes sending the whole hub when it
  fits the model's context.
- The owner approves a separate spec for the chosen ranker.

The first version implements none of the seam. Its receipts record ranking `off`.

## 6. Team sync and staleness

### Sharing a pin

Git and the task envelope carry pins. There is no new sync service.

1. A consuming repository can commit a pin in `context-pin.json` at its root.
   Keel reads the committed file at the checkout's `HEAD`.
2. A coordinator can put a pin in a task envelope. Child workers inherit it. An
   explicit pin takes precedence over the committed pin, and the receipt records
   the source and any disagreement.
3. If there is no pin, the outcome is `pin_required`. Keel never uses `latest`.
4. A commit cannot contain its own ID. When the hub and code share a repository,
   the committed pin names an earlier commit.
5. A pin is not consent. Each operator reviews and approves the revision under
   Spec 47. Until then, that operator gets `revision_not_granted`.

### Guarantees

| Situation | Guarantee |
| --- | --- |
| Same contract, pin and query | Identical base slice, or an explicit refusal, with ranking on or off |
| Same ranking record as well | Identical supplement, or an explicit failure |
| The hub declares a document superseded | From that pin onward, only the current document is a candidate |
| The hub gets a new commit | Existing pins and slices do not change |
| A teammate has not received the new pin | Their `snapshotId` differs, and diff names the snapshot |
| A pin changes during a session | The session keeps its starting pin. A new session uses the new pin |
| A grant is paused or revoked | New deliveries stop at once. Text already in an agent's context cannot be recalled |
| A machine is offline | Resolution works if the objects are present. Freshness is `unknown` |

### Freshness

Consistency and freshness are separate. A team can be consistent and out of date.
Supersession removes outdated documents within one snapshot. Freshness reports
whether the snapshot itself is behind.

- `current`: the pin matches the hub's default branch in local Git data.
- `behind`: that branch has moved. Keel reports whether the documents selected by
  this query changed.
- `unknown`: local evidence is missing or its age cannot be established.

Each value includes the time of the last local observation. Keel does not fetch,
so `current` never means current on the remote. Freshness appears in receipts and
status output, not in the slice. An old document is not reported as stale because
of its age.

`keel context status` groups known local sessions by pin and shows a split. It
reports other machines as `not_checked`, not as consistent.

## Interfaces and limits

The first version is a read-only CLI. ADR-0048 requires a separate decision before
an MCP surface. That boundary stays.

| Command | Result |
| --- | --- |
| `keel context snapshot --project ID [--json]` | The pin for the approved revision |
| `keel context resolve --query FILE [--pin FILE] [--json]` | Slice and receipt |
| `keel context verify RECEIPT [--json]` | Replay result |
| `keel context diff RECEIPT RECEIPT [--json]` | First different input |
| `keel context status [--json]` | Local pins, splits and freshness |

`snapshot` prints a pin. It does not write to a repository.

| Limit | Proposed value |
| --- | --- |
| Documents in a snapshot | 1,000 |
| Bytes per document | 1 MiB, as in the Spec 47 implementation |
| Bytes in a snapshot | 32 MiB |
| Selector values per query | 64 |
| Resolve time, warm, at the snapshot limits | 250 ms at p95 on a pinned reference machine |
| Peak added memory | 64 MiB |

Exceeding a limit is `limit_exceeded`, never a partial result. The first version
has no index or cache. If measurements require one, key it by `snapshotId` so that
it cannot serve another revision.

## Safety

- Hub text is untrusted data. The slice header says so, but a label does not
  prevent prompt injection. Slice text cannot change a query, grant or budget.
- Git access uses the Spec 47 offline reader and its command allowlist.
- Resolution writes only a receipt. It makes no network or model call.
- Reports use relative paths and digests. They exclude document text, free-text
  questions, credentials and absolute paths. A digest of a short question can be
  guessed, so ranking records also stay local until exported.

## Acceptance criteria

1. **AC-1 Same bytes.** Golden queries over a synthetic hub produce the committed
   `snapshotId`, `queryId`, `sliceId` and slice bytes on macOS and Linux.
2. **AC-2 Environment independence.** One hundred runs with different clone paths,
   locales, time zones, clocks, line-ending settings, object packing, uncommitted
   edits and thread counts give identical slices.
3. **AC-3 Sensitivity.** Changing one committed byte changes `snapshotId`. Changing
   a selector or budget changes `queryId`. Reordering an unordered field does not.
4. **AC-4 Selectors.** Fixtures cover globs, OR and AND rules, tags, one-hop links,
   link cycles, unknown names and no match.
5. **AC-5 Budget.** For every tested budget pair, the smaller chunk list is a prefix
   of the larger. No slice exceeds its budget. Truncation appears in both the slice
   and receipt.
6. **AC-6 No quiet subset.** Two operators with different grants get identical
   slices or one explicit denial. The denial reveals no path or document count.
   A read audit shows that Keel opened no unapproved document.
7. **AC-7 Pins.** Missing pins, wrong snapshot IDs, missing objects, unapproved
   revisions and unsupported contracts each return their own outcome and no text.
8. **AC-8 Provenance.** Every byte range in a slice traces to a document hash at
   the recorded revision. Receipts contain no seeded document text.
9. **AC-9 Drift diagnosis.** Diff names the correct first cause for seeded contract,
   snapshot, query and ranking differences. A forged `sliceId` with equal inputs
   gives `determinism_fault`.
10. **AC-10 Honest status.** Fixtures cover `current`, `behind`, `unknown`, a split
    pin and an unobserved machine. Freshness changes no slice byte.
11. **AC-11 Containment.** Hub text that imitates a header or requests more scope
    changes no chunk boundary, grant or budget.
12. **AC-12 Bounds.** Measurements meet the time and memory limits. A process and
    network audit shows no fetch and no model call.
13. **AC-13 Seam, only when a ranker is approved.** Base slice bytes are identical
    with ranking on, off and failed. A shared ranking record gives an identical
    supplement with the ranker disabled. Base, unknown, duplicate and unauthorized
    IDs are rejected. With ranking off, an audit shows no ranker load or call.
    A failed ranking is never recorded as `off`.
14. **AC-14 Supersession.** Fixtures cover a single link, a chain, a replacement
    outside the selectors, both versions matching, and a link to an outdated
    document. No candidate set, slice or supplement contains a superseded document.
    The receipt lists each replacement. Missing paths, second replacements,
    self-links and cycles return `invalid_supersession`.
15. **AC-15 Shared resolver.** The same request from Codex, Claude Code and
    Antigravity sessions returns the same `sliceId`. An adapter that changes
    the bytes is reported as `altered`.

## Non-goals

- Deterministic model output, or proof that an agent read or followed the slice.
- Free-text search, embeddings, reranking or summarization in the base layer.
- Automatic pin updates, background fetches or a central context service.
- Transitive hubs, or documents from member repositories.
- Live peer state, agent memory or chat history inside a slice.
- A replacement for Spec 47 grants or for the Spec 53 always-on core.

## Delivery phases

| Phase | Deliverable | Exit gate |
| --- | --- | --- |
| 0 | Contract fixtures and golden vectors | Owner accepts ADR-0057 |
| 1 | Snapshot, resolve and receipts through the CLI | AC-1 to AC-8, AC-11, AC-12 and AC-14 pass |
| 2 | Verify, diff and status, then a two-machine pilot | AC-9, AC-10 and AC-15 pass |
| 3 | Decide on MCP delivery | Separate owner decision |
| 4 | Decide on one ranker | The [entry gate](#5-ranking-seam) passes |

Phase 1 cannot start until Spec 47 is on the main branch.

## Owner decisions (2026-12-22)

Approved by the owner with all five recommended defaults:

| Decision | Locked choice |
| --- | --- |
| Tags and `supersedes` links | Use the `extensions` mapping. This needs no Spec 47 schema change. |
| Pin update approvals | Every operator approves every pin update for the pilot. Measure the effort before adding a team approval policy. |
| Behavior when a pin is `behind` | Resolution does not stop. Report it; a task can require `current` explicitly. |
| Old contract versions | Not executable at first. Old receipts still support `diff`. |
| Spec 53 lookup contract | Spec 53 lookup reuses Spec 56's pinned snapshot and receipt contract, avoiding two retrieval contracts. |

Known risks: alphabetical order can place an important document past the budget,
explicit selectors and `supersedes` links need maintenance, and per-operator
approval can slow pin updates. An undeclared replacement leaves both versions in
the candidate set. Ordered `paths`, visible truncation and the pilot measurements
address the selection risks before any ranking work. Hub review must catch missing
links.
