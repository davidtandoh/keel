# Spec 47: Context Hub v1 and Projects Pilot

- **Linked ADR:** ADR-0048
- **Status:** Approved
- **Approved:** 2026-12-19

## At a glance

A repository declares its project context in one committed file. Keel
validates that file offline, previews it without reading siblings, and
serves only what the operator approved.

```text
context-hub.yaml ──validate──▶ report (context health)
        │
  selected scope ──preview──▶ candidates │ tracked │ hints   (no writes)
        │
   plan (token) ──confirm once──▶ grant ──resolve──▶ approved doc + receipt
        └──cancel──▶ nothing written
```

Takeaway: a declaration describes a project; only a confirmed plan grants
access, and only to approved entry points at one Git revision.

## Problem

Agents need a project's overview, decisions, specs and runbooks. Keel has a
repository audit and a catalog, but neither says which documents form a
project's context or whether the operator approved them. A file committed in
one repository must not be able to widen what Keel fetches, indexes or serves
from another.

## Terms

| Term | Meaning |
| --- | --- |
| Hub | A repository whose manifest has `kind: hub`. It owns the project identity and entry points. |
| Member | A repository listed in a hub's `members`. It may carry an optional `kind: member` root pointer. |
| Checkout | A local working copy. A checkout is a location, never an identity. |
| Grant | An operator-owned approval record in Keel's state directory. |
| Context health | The state of the declared context. It never describes code or build health. |

## 1. Discovery

1. Keel reads one committed UTF-8 `context-hub.yaml` at the repository root.
   Keel reads the committed object at a resolved revision, not the working
   tree.
2. Keel looks only inside a discovery scope that the operator selects: the
   scope directory and its immediate child checkouts. Hidden and symlinked
   children are skipped.
3. A missing file is `not_declared`. It is not an error.
4. A manifest is not permission to fetch, index, execute or surface content.
5. v1 has no heuristic identity, no pointer chains and no transitive
   discovery. Legacy files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`,
   `.cursorrules`, `context.md`, `docs/context.md`) appear as separate,
   non-authoritative hints. Keel checks only that they exist.

## 2. Identity

1. Both kinds require `version: 1`, `kind` and a non-nil UUID `projectId`.
2. A hub also requires `name`, `canonicalRepo` and `entryPoints.overview`.
   A member pointer also requires `hub`.
3. The catalog identity is the UUID. It is not a folder, checkout or display
   name.
4. Keel resolves the selected ref to an exact commit SHA before it inspects
   tracked content and reports that `revision`. Refs resolve from local
   objects only.
5. A member pointer is a `hint` until a hub checkout in scope declares the
   same `projectId` and lists the originating repository. It is then
   `confirmed`. A hub that declares another project makes it a `mismatch`.
6. For each hub member with a local checkout, the backlink is `declared`,
   `not_declared` (no root pointer, not an error) or `mismatch` (the pointer
   names another hub or project, an error). Without a local checkout or ref
   it is `not_checked`; Keel does not fetch to find out.

## 3. Format

1. Values use JSON-compatible YAML: mappings with string keys, sequences,
   strings, finite numbers, booleans and null.
2. Keel rejects duplicate keys at any depth, unknown core keys, unsupported
   versions, anchors, aliases, tags, multiple documents and non-finite,
   octal or hexadecimal numbers.
3. An optional `extensions` mapping holds non-authoritative metadata. Its
   keys must be namespaced, for example `org.example.tool`.
4. Entry-point roles are `overview` (required for a hub) and optional
   `decisions`, `specs` and `runbooks`. Each value is a repository-relative
   tracked file or directory.
5. Keel rejects absolute paths, `..` escapes and committed symlinks that
   resolve outside the repository. A symlink that stays inside is followed.
6. Keel checks local Markdown links in each declared file, and in the
   Markdown files directly inside a declared directory. External URLs,
   anchors, fenced code and inline code are skipped. A link target must be
   tracked at the same revision.

Issue codes: `duplicate_key`, `unknown_key`, `unsupported_version`,
`invalid_type`, `invalid_value`, `invalid_uuid`, `missing_field`,
`invalid_extension`, `invalid_repo`, `ambiguous_repo`, `duplicate_member`,
`absolute_path`, `path_escape`, `symlink_escape`, `symlink_loop`,
`not_tracked`, `broken_link`, `backlink_mismatch`, `too_large`, `not_utf8`,
`invalid_yaml` and `unreachable`.

### Example A: single repository, hub and code

```yaml
version: 1
kind: hub
projectId: "2c53f593-b6ab-488d-a493-4cc4f7688499"
name: Infra
canonicalRepo: https://git.example.org/ops/infra.git
entryPoints:
  overview: README.md
  decisions: adr/README.md
  specs: keel/docs/specs/README.md
  runbooks: runbooks/README.md
```

### Example B: dedicated hub with sibling repositories

```yaml
version: 1
kind: hub
projectId: "87ec515d-4c38-4430-a366-8f55bd13f506"
name: Example Platform
canonicalRepo: https://git.example.org/team/platform-meta.git
entryPoints:
  overview: context.md
  specs: docs/specs
  runbooks: docs/runbooks
members:
  - repo: https://git.example.org/team/platform-api.git
    ref: main
  - repo: https://git.example.org/team/platform-web.git
```

Optional root pointer in a listed member:

```yaml
version: 1
kind: member
projectId: "87ec515d-4c38-4430-a366-8f55bd13f506"
hub: https://git.example.org/team/platform-meta.git
```

Sample UUIDs are not assigned IDs.

## 4. Membership and repository identity

1. `members` is an optional list of `{repo, ref?}`. Without `ref`, Keel uses
   the locally recorded remote default branch, then `HEAD`.
2. The hub repository is implicit and may also contain code. Listing the hub
   again, or one repository twice, is `duplicate_member`.
3. Ordinary SSH and HTTPS URLs share the key `host/path` when host and path
   match: `https://host/o/r.git`, `ssh://git@host/o/r` and `git@host:o/r.git`
   are one repository.
4. A host without a domain (an SSH config alias or relay) is ambiguous. Keel
   does not guess. The operator links that checkout to one canonical URL
   with `link_checkout`. A manifest must use canonical URLs.
5. Several checkouts of one repository, at different revisions, stay
   separate checkouts under one identity.
6. Keel never replaces an approved hub when another canonical repository
   claims the same UUID.

## 5. Approval and lifecycle

1. Discovery observations and operator-owned grants are separate records.
   Preview and validation never write.
2. `plan_tracking` returns a single-use token and a plan with the owner,
   project ID, hub identity, exact reviewed revision, manifest digest,
   selected member subset, unselected members and document scope. Keel
   stores only the token's SHA-256 digest. A plan expires after 15 minutes.
3. `confirm_tracking` requires the same owner. A wrong owner is rejected and
   does not consume the token. Any other attempt consumes it.
4. Confirmation re-validates the hub. A changed revision or manifest digest
   is a stale plan and writes nothing. A UUID already approved for a
   different canonical hub is rejected and the approved hub is unchanged.
5. `cancel_plan` removes the pending plan. It writes no grant, link or index
   state.
6. Grants live in `<state>/context-hub/grants.json` (owner-only, atomic
   writes) and survive restart. Pending plans live in
   `<state>/context-hub/plans.json`, which is rewritten atomically. Consuming
   or cancelling a plan deletes no file.
7. Refresh reads the hub's current manifest locally. It adds newly declared
   members as suggestions, never as approvals, and reports
   `review_required` when the revision moved. Members declined at review
   are not suggested again.
8. Pause and untrack stop reads, sync and queue/index eligibility. Neither
   deletes local content. An untracked hub can be reviewed again.
9. Access loss (`access_lost`) records the repository, reason and time,
   stops refresh and sync, and suppresses cached content by default.
10. Context health is `valid`, `broken`, `access_lost`, `unreachable` or
    `not_checked`. Every report also carries `code_build_health:
    not_checked`. Keel never infers stale guidance from document age.

## 6. Scoped runtime delivery interface

`resolve_agent_context(project_id, repo?, path)` returns a document and a
receipt.

1. Keel delivers a file only when the grant is active, has no access loss,
   and the path is an approved entry-point file or lies under an approved
   entry-point directory.
2. Keel reads the blob at the approved revision. Later commits and working
   tree edits are not delivered.
3. Denial reasons: `not_tracked`, `repo_not_approved`,
   `outside_document_scope`, `paused`, `untracked`, `access_lost`,
   `not_a_file`, `not_tracked_at_revision`, `unreachable` and `not_utf8`.
4. Approved members are eligible for tracking but carry no document scope
   in v1, so a member path is `outside_document_scope`.
5. The receipt records outcome, reason, project, repository, normalized
   path, revision, byte count and SHA-256. It never copies document text.
6. Broad MCP exposure is intentionally not shipped in v1.

## Interfaces

| Surface | Commands or endpoints |
| --- | --- |
| CLI | `keel context-hub validate <path> [--ref R] [--scope DIR] [--json]`, `preview <scope>`, `state`, `plan --hub P [--member URL]... [--role R]... [--scope DIR]`, `confirm <token>`, `cancel <token>`, `link-checkout --repo URL --checkout P`, `lifecycle <project-id> pause\|resume\|untrack\|refresh\|access-lost`, `resolve --project ID --path P [--repo URL]` |
| Studio | `GET /api/context-hub/state`; `POST /api/context-hub/{preview,plan,confirm,cancel,link-checkout,lifecycle}` |

`validate` exits non-zero for `broken` or `unreachable`. Studio POSTs need
the strict local operator session (cookie, `X-Keel-Token` and local
origin), because they name local paths. Studio plans and confirmations
always use the local operator account as owner.

## Safety

- Git runs through the shared offline runner: no hooks, no user
  configuration, no prompts and `protocol.allow=never`. The context-hub
  reader also allows only `rev-parse`, `ls-tree`, `cat-file` and `config`.
- Preview reads root manifests, and for hub candidates only, the declared
  entry points it validates. Its audit reports zero network operations,
  fetches, clones, indexed documents, writes and sibling document reads.

## Explicit non-goals

- No fetching, cloning or indexing of any repository.
- No MCP tool, background sync or queue integration.
- No change to the existing `keel projects` audit or catalog.
- No migration of real repositories to prove the format.

## Verification plan

| Requirement | Evidence in [`spec47_context_hub.rs`](../../tests/spec47_context_hub.rs) |
| --- | --- |
| Format violations | `format_violations_are_rejected_with_specific_codes` |
| SSH/HTTPS identity | `ordinary_ssh_and_https_urls_share_identity_but_aliases_do_not` |
| Single repository | `fresh_single_repo_validates_offline_at_an_exact_revision` |
| Example A | `infra_style_hub_and_code_layout_validates_without_changes` |
| Symlink, link, tracking | `git_backed_violations_break_context_health` |
| Backlinks | `member_backlinks_are_not_declared_or_mismatched` |
| Example B, subset approval | `multi_repo_preview_lists_proposed_members_and_tracks_only_the_approved_one` |
| Read-only preview | `preview_never_fetches_clones_indexes_or_writes` |
| Divergent checkouts | `divergent_checkouts_stay_separate_from_repository_identity` |
| Manual alias link | `ambiguous_ssh_alias_requires_a_manual_checkout_link` |
| Cancel | `cancel_writes_no_grant_and_burns_the_plan` |
| Restart, single use | `approval_is_durable_across_restart_and_confirmation_is_single_use` |
| Wrong owner | `wrong_owner_is_rejected_without_burning_the_token` |
| Stale manifest | `stale_revised_manifest_is_rejected` |
| Duplicate UUID | `duplicate_project_id_from_another_hub_cannot_replace_the_approved_hub` |
| Refresh | `refresh_suggests_newly_declared_members_without_approving_them` |
| Pause and untrack | `pause_and_untrack_stop_reads_without_deleting_local_content` |
| Access loss | `access_loss_stops_sync_and_suppresses_cached_content` |
| Scoped delivery | `scoped_delivery_serves_only_approved_entry_points_at_the_approved_revision` |
| Studio API | `studio_api_runs_the_approval_flow_for_the_local_operator_only` |

Studio component tests live in
[`ContextHubPanel.test.tsx`](../../ui-src/src/components/ContextHubPanel.test.tsx).
A live pilot on real repositories and an approved agent run are separate
acceptance steps.
