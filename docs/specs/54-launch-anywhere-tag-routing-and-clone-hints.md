# Spec 54: Launch Anywhere, Tag Routing and Clone Hints

- **Linked ADR:** ADR-0055
- **Status:** Approved (Approved: 2026-12-22, by the owner)
- **Target:** after approval of remote worker dispatch (see [Dependencies](#dependencies) and [Spec 57](57-remote-job-dispatch-and-guarded-clone.md))

Approved on 2026-12-22 by the owner. Phase 0 (remote `job.dispatch` addendum) is
recorded in [Spec 57](57-remote-job-dispatch-and-guarded-clone.md) and ADR-0058.

## At a glance

An operator should not have to compare machine health by hand, or discover after
launch that a machine had no copy of the project.

```text
picker choice ──▶ filter ──────────▶ rank ───────▶ one machine ─▶ Review plan ─▶ Confirm
 one machine      health, stop,      Green first,  + folder or     machine,       re-check that
 Anywhere         agent, account,    headroom,     clone path      reason,        machine only
 With a tag       tags, repository   stable ID                     clone path
```

Takeaway: Keel proposes one machine and shows why. The operator confirms that
machine, and Keel never changes it afterwards.

## Problem

The [launch picker](../../ui-src/src/components/LaunchPicker.tsx) lists machines
one by one. Three gaps remain:

1. **No automatic choice.** The operator must read each machine's health and
   guess which one has room.
2. **No way to state a need.** A build that needs Linux or a GPU can only be sent
   to a machine by name. That choice breaks when machines change.
3. **No repository check.** Projects come from the Studio machine. The picker
   cannot say whether another machine has the same repository.

## Goals and non-goals

Goals:

- Add **Anywhere**, a health-aware choice across the fleet.
- Add **With a tag**, the same choice limited to machines with declared tags.
- Show whether each machine has the repository, and any clone path, before launch.
- Give the same result for the same evidence, with a reason for every exclusion.

Non-goals:

- No queue, retry loop, load balancer or movement of a running worker.
- No override of Red, a stop or an unknown state.
- No change to `keel route`, factory routing or governor thresholds.
- No tag inference from host names, profiles or hardware.
- No copying of credentials, uncommitted files or unpushed commits.

## Current behaviour

These facts come from the source on the base branch.

| Area | Today | Effect on this design |
| --- | --- | --- |
| Remote launch | The `job.dispatch` schema in [actions](../../src/actions.rs) accepts `agent`, `cwd`, `prompt` and `profile_config_dir`. It has no `host`, so the picker disables SSH machines | Remote dispatch must come first |
| Admission | [`governor::evaluate`](../../src/governor.rs) uses RAM, free disk and active OS memory pressure | Placement reuses this verdict |
| Swap | Swap use is diagnostic. The governor and router do not use it to admit work | Placement shows swap but does not rank on it |
| Load | The [router](../../src/router.rs) uses load per core for ranking, not admission | Placement does the same |
| Yellow | [Spec 20](20-host-housekeeping-and-yellow-admission.md) defines an opt-in soft Yellow. The present evaluator has no input that yields Yellow with healthy RAM, healthy disk and no pressure | In practice, only Green passes today |
| Launch gate | Detached workers use the standard policy in [`run::admit`](../../src/run.rs), which requires `allow_background_spawns` | Every picker launch counts as background work |
| Stop | [Control state](../../src/control.rs) is local to each machine. The host probe does not report it | Placement needs a new probe field |
| Plan | A plan lasts five minutes. A refused worker start does not consume it | Confirm keeps these rules |
| Host order | [`Fleet.hosts`](../../src/schema.rs) is a sorted map. File order is not kept | Host ID is the stable order |
| Labels | Hosts have a closed `capabilities` list for Keel roles and a `profile`. Catalog `tags` describe repositories. No free-form host tag exists | Tags need a new field |
| Projects | [Project discovery](../../src/projects.rs) scans one local folder, at most 64 repositories, and returns names and paths | Remote discovery and repository identity are new |

### Dependencies

Remote `job.dispatch` is outside [Spec 44](44-workers-page-v1.md). It needs its
own approved scope for a remote working folder, job record, stop and recovery.
Until the server advertises it, Anywhere and With a tag stay disabled. This spec
does not approve remote dispatch.

## Shared placement contract

Anywhere and With a tag use one mechanism. Anywhere is a tag request with an
empty tag list.

The `job.dispatch` schema gains two optional fields:

```json
{
  "agent": "codex",
  "prompt": "Fix the failing date test",
  "repo": "git.example.com/acme/payments-api",
  "placement": { "strategy": "auto", "tags": ["linux", "gpu"] }
}
```

- `placement` and an explicit `host` are mutually exclusive.
- `repo` replaces `cwd` for automatic placement and for a named remote machine.
  The server resolves the folder.
- The client never sends a clone path or a claimed health state.
- The picker offers a choice only when the server's schema advertises the field,
  as [capabilities](../../ui-src/src/lib/capabilities.ts) already does for `host`.

The filter and ranking form a pure function beside the router. It reuses the
router's host rejection rules. It does not probe, read a clock or start work.

## Part 1: Anywhere

Label: **Anywhere**. Description: "Picks whichever device is free."

### Eligibility

A machine must pass every check. Keel records all failures, not only the first.

| Check | Passes when | Reason code |
| --- | --- | --- |
| Reachable | The current probe answered within its deadline | `unreachable` |
| Fresh | The evidence meets [the freshness rule](#freshness) | `stale` |
| Not stopped | The Studio machine and the target both report no active stop | `stopped`, `stop_unknown` |
| Health | Green, or Yellow with `allow_background_spawns: true` | `governor_red`, `governor_yellow`, `governor_unknown` |
| Worker slot | The known worker count is below the effective cap | `worker_cap_reached`, `worker_count_unknown` |
| Agent | The chosen agent is present on the target | `agent_missing`, `agent_not_checked` |
| Account | The account passes the router's sign-in and quota rule | `account_not_ready` |
| Tags | The machine has every requested tag | `tag_mismatch` |
| Repository | The repository is present, or a safe clone target is known | `repo_not_checked`, `clone_path_taken`, `clone_unavailable` |

An unknown value never passes. For Yellow, the effective cap is the lower of
`yellow_max_background_workers` and `max_concurrent_workers`.

A stop on the Studio machine blocks every launch. A stop on another machine
excludes only that machine.

### Ranking

Compare eligible machines in this order. Stop at the first difference.

1. Green before Yellow.
2. Higher headroom band.
3. Repository present before a clone.
4. Lower host ID in byte order.

Headroom is the smallest of four integer percentages, because one exhausted
resource is enough to slow the machine.

| Input | Percentage |
| --- | --- |
| RAM | Distance to the Yellow limit: `(limit - used) / limit`, where `limit` is `total × max_ram_used_percent / 100` |
| Disk | Free space above the floor: `(free - min_free_disk_gb) / free` |
| Workers | Free slots: `(cap - active) / cap` |
| Load | Idle share: `1 - load_1m / cpu_cores` |

Clamp each value to 0–100 and round down. A missing load value or core count
gives 0. Round headroom down to a multiple of 10 to form the band. Bands stop
small sample changes from moving the choice.

Example with a cap of 4 workers and other thresholds at their defaults:

| Machine | State | RAM | Disk | Workers | Load | Band | Result |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `linux-worker-01` | Green | 63 | 96 | 50 | 75 | 50 | Chosen |
| `mac-mini-01` | Green | 41 | 90 | 75 | 80 | 40 | Eligible |
| `laptop-local` | Red | – | – | – | – | – | `governor_red` |

### Freshness

- Measure age from the time the Studio machine received the sample. Do not trust
  clocks on other machines.
- The picker may show a cached sample up to 15 seconds old, which matches the
  current status cache. It shows the age.
- An older sample shows as **Checking** and cannot support a preview.
- **Review plan** always takes new samples. It never plans from the preview cache.
- **Confirm** takes a new sample from the chosen machine.

### When no machine qualifies

Keel blocks Review plan and lists each machine with its reasons. It does not
relax a rule, drop a tag, queue the task or use the Studio machine instead. The
operator can refresh, change the tags or pick a machine by name.

### Preview, plan and confirm

1. **Picker.** The Anywhere row shows the likely machine: "Now:
   `linux-worker-01`". The preview can change as samples change.
2. **Review plan.** The server resolves the machine again. The plan stores the
   request, config digest, host ID, evidence, exclusions, repository identity,
   folder and any clone step. If the machine differs from the preview, the
   drawer says so before the Confirm button.
3. **Confirm.** The server checks the stop state, expiry, config digest and all
   eligibility rules for the planned machine. It checks the repository state and
   path again. The launch on the target then passes its own admission gate.
4. **Refusal.** If a check fails, nothing starts. Keel shows the reason and
   offers **Review a new plan**. That action resolves again and needs a new
   Confirm.

If the planned machine is still eligible but no longer ranks first, Keel uses
the planned machine. After Confirm, Keel never selects another machine, even if
a clone or launch fails.

## Part 2: With a tag

### Configuration

Add an optional `tags` list to each host in `fleet.yaml`:

```yaml
hosts:
  laptop-local:
    profile: laptop
    connection: {kind: local}
    tags: [macos]
  linux-worker-01:
    profile: linux-worker
    connection: {kind: ssh, identity: linux-worker-01.example}
    tags: [linux, gpu, high-mem, ci]
```

Tags are operator claims. Keel gives none of these example words a special
meaning. `capabilities` keeps its present role: it selects Keel features and
stays a closed list.

### Validation

- Each tag matches `^[a-z0-9][a-z0-9-]{0,31}$`.
- A host has at most 16 tags. A request has at most 8.
- Upper case, spaces and duplicates are errors. Keel does not silently change
  them. The error names the host and the invalid tag.
- A request for a tag that no host declares is an error, because it is probably
  a spelling mistake.

The current schema rejects unknown host fields. An older Keel binary therefore
rejects a config that uses `tags`. Upgrade every binary that reads the config
before adding the field.

### Matching

A machine must have **all** requested tags. `linux` plus `gpu` describes a job
that needs both. With "any" matching, a second tag would widen the choice and
could send the job to a machine that cannot run it. An operator who accepts
either of two groups can declare a shared tag for them.

### Behaviour

- The picker lists the tags declared in the fleet with a machine count.
- Tag filtering runs with the other eligibility checks. Ranking is unchanged, and
  a single match still needs to pass every check.
- If no machine has the full combination, Keel names the requested tags. If
  machines match but none is eligible, Keel lists their reasons.
- If no host declares tags, the row is disabled and explains how to add them.

## Part 3: Clone hints

### Repository identity

Keel compares repositories by normalized remote URL, never by folder name.

1. Read `remote.origin.url` from local Git configuration. If `origin` is absent
   and exactly one other remote exists, use it. Otherwise identity is unknown.
2. Parse HTTPS, SSH and `user@host:path` forms.
3. Remove the scheme, user name, password, query, fragment and default port.
4. Lower-case the host. Keep the case of the path, because some servers
   distinguish it.
5. Remove trailing slashes and one trailing `.git`.

Both `https://git.example.com/acme/payments-api.git` and
`git@git.example.com:acme/payments-api` become
`git.example.com/acme/payments-api`. A fork has a different identity.

The `normalize_source_url` helper in [component checks](../../src/component.rs)
lower-cases the full URL and does not join SSH and HTTPS forms. It is not
sufficient for this purpose. Local-path remotes have no shared identity.

### Repository state

The target reports identities from a bounded, read-only scan of its workspace
roots. The scan does not contact the Git server.

| State | Evidence | Picker text |
| --- | --- | --- |
| Present | A checkout has the same identity | No hint. The plan shows its path |
| Absent | A complete scan found no match | "Clones `payments-api` there first" |
| Unknown | The machine was not reached, the scan failed or hit a limit, or identity is unknown | "Not checked", with the reason |

A partial scan can prove that a repository is present. It cannot prove absence.
Results can be cached for 60 seconds in the picker. Review plan scans again. If
the state is still unknown, Keel cannot show a truthful plan, so it blocks.

If several checkouts match, Keel uses workspace root order, then path order. The
plan names the chosen path and says that others exist.

### Clone path

Add an optional `workspace_roots` list to each host:

```yaml
  linux-worker-01:
    workspace_roots: [/srv/projects]
```

- Entries are absolute or start with `~/`. `~` expands on the target.
- Keel scans every entry and clones into the first.
- Without the field, the target uses its own Keel workspace default.
- The folder name is the last path part of the repository identity. It must be
  one safe path component.
- The example resolves to `/srv/projects/payments-api`.
- If the path exists with other content, the machine is ineligible with
  `clone_path_taken`. Keel does not overwrite it or invent another name.

### Clone step

The clone is part of the `job.dispatch` plan.

1. Review plan shows the machine, a remote URL without credentials, the full
   path and the starting branch.
2. After Confirm and admission, the target clones into a new temporary folder
   inside the same workspace root.
3. Keel checks the identity and moves the folder to the final path. It fails if
   that path now exists.
4. Keel runs admission again, because a clone can take minutes and use disk.
5. The worker starts.

The clone uses the target's own Git access, without prompts or agent forwarding.
It does not run repository hooks or fetch submodules. It has a configured time
limit. Large-file content is not fetched unless the owner approves that scope.

A new clone starts from the remote default branch. The plan states that local
changes and unpushed commits are not included.

If the clone fails, no worker starts. Keel removes only the temporary folder that
it created. If the second admission check fails, the completed clone stays and
the receipt records its path.

### Hints for automatic choices

Anywhere and With a tag have no repository state of their own. Their preview
shows the hint for the resolved machine: "Now: `linux-worker-01`. Clones
`payments-api` there first." The hint changes with the preview. Before a project
is selected, no hint appears.

## Interface text

| Situation | Text |
| --- | --- |
| Anywhere row | "Anywhere. Picks whichever device is free." |
| Preview | "Now: `linux-worker-01`. Green, most headroom. Checked 6 seconds ago." |
| Tag row | "With a tag. Picks a free device that has every tag you choose." |
| No tags declared | "No machine has tags yet. Add `tags` to a host in `fleet.yaml`." |
| No eligible machine | "No machine can take this now." Then one reason per machine |
| No tag match | "No machine has both `linux` and `gpu`." |
| Clone in plan | "Clones `payments-api` to `/srv/projects/payments-api` on `linux-worker-01`, then starts Codex there." |
| Clone limit | "Starts from the remote default branch. Unpushed work on this machine is not included." |
| Changed before plan | "`mac-mini-01` is no longer free. This plan uses `linux-worker-01`." |
| Refused at confirm | "`linux-worker-01` is now Red: RAM usage is at or above 95%. Nothing started." |

The default stays the first machine that can be picked. Anywhere is an explicit
choice.

## Accessibility

- Anywhere and With a tag join the existing **Where** radio group. Arrow keys,
  Tab and Space work as they do for a machine.
- Tags are a labelled checkbox group. It follows the tag row in focus order and
  is available only when that row is selected.
- Link each hint and disabled reason to its radio with `aria-describedby`.
- Announce a changed preview in one polite live region, only when the machine or
  clone state changes. Do not announce sample age.
- Use text for every state, and show full paths as wrapping, selectable text.
- After a refusal, move focus to the reason. **Review a new plan** comes next.

## Privacy and generic design

- Core code contains no host name, tag value, repository name or user path.
- Remove credentials from remote URLs before storage, display, logs or receipts.
- Keep the full path in the local plan and receipt. Omit tags, repository
  identities and paths from shared reports and MCP output by default.
- Send a target only the selected repository identity. Receive a match result
  and matching paths, not a list of every project.
- Never insert tags, paths or remote URLs into a shell command as text.

## Limits

- The pure decision takes under 1 ms for 128 hosts, the schema maximum.
- Probes run with bounded concurrency and one 10-second plan deadline. A slow
  machine becomes `unreachable` and does not delay the others.
- Each target scan reads at most 64 repositories.
- Hub evidence uses at most 4 MiB. Keep only the current sample for each host.
- Automatic preview reuses status refreshes. It adds no polling loop.

## Delivery phases

| Phase | Deliverable | Exit gate |
| --- | --- | --- |
| 0 | Remote `job.dispatch`, approved under its own record | A named SSH machine works through plan and confirm |
| 1 | `tags`, `workspace_roots`, identity parser and pure placement function | The pure parts of AC-1 to AC-7 pass offline |
| 2 | Repository state for named machines, then the guarded clone step | AC-8 to AC-11 pass |
| 3 | Anywhere and With a tag in plan, confirm and Studio | All criteria pass |

Phase 1 can proceed without phase 0. It must not expose an unusable choice.

## Acceptance criteria

1. **AC-1 Eligibility.** Each failed check excludes its machine with a reason.
   Red, unreachable, stopped, stale and unknown machines are never chosen.
2. **AC-2 Ranking.** Fixtures cover Green before Yellow, band edges, each limiting
   resource, missing load, repository preference and host ID ties.
3. **AC-3 Determinism.** One hundred shuffled inputs give the same decision and
   ordered reasons.
4. **AC-4 No fallback.** With no eligible machine, no plan is created and every
   machine has a reason.
5. **AC-5 Freshness.** Evidence at 15 seconds supports a preview; older evidence
   does not. A wrong remote clock has no effect. Plan and confirm use new samples.
6. **AC-6 Tags.** Tests cover valid, invalid, duplicate and maximum tags, all-tag
   matching, unknown tags, empty matches and configs without tags.
7. **AC-7 Identity.** HTTPS, SSH, ports, credentials, `.git`, path case, forks,
   missing remotes and equal folder names give the specified result.
8. **AC-8 Repository state.** A failed or limited scan shows "Not checked". It
   never shows a clone hint or claims absence.
9. **AC-9 Clone disclosure.** No clone starts before Confirm. The confirmed plan
   contains the machine, credential-free remote and exact path.
10. **AC-10 Clone safety.** Existing folders, symlinks, path races, unsafe names,
    prompts, time limits and failed clones never overwrite data or start a worker.
11. **AC-11 Second admission.** If the target turns Red or stops during a clone,
    the worker does not start and the receipt records the clone.
12. **AC-12 Confirm.** If the planned machine becomes ineligible, nothing starts
    on any machine. A new choice needs a new plan and Confirm. If it only loses
    first place, the launch stays there.
13. **AC-13 Honest interface.** Without server support, the new choices are
    disabled with a reason. Preview, plan and receipt name the machine clearly.
14. **AC-14 Accessibility.** Browser tests cover keyboard use, descriptions,
    preview announcements, narrow screens and focus after refusal.
15. **AC-15 Privacy.** Seeded credentials, tags and private paths do not appear
    in shared reports or default MCP output.
16. **AC-16 Limits.** Fixtures at 128 hosts and 64 repositories meet the limits
    above. One stalled host does not delay the plan past its deadline.
17. **AC-17 Compatibility.** Configs without the new fields and named-machine
    launches behave as before. `keel route` decisions do not change.

## Risks and open questions

| Question for the owner | Recommended default |
| --- | --- |
| Should an existing checkout outrank more headroom? | No. Use it only within the same headroom band. |
| Should Anywhere become the default choice? | No. Decide after field use. |
| Should an account with unknown quota be eligible? | No. Match the router. |
| Should clones support large files, submodules or a chosen branch? | Not in the first version. |

Known risks:

- Two launches can choose the same machine at once. Admission is the final check,
  but a sample does not reserve RAM or disk.
- A wrong tag sends work to an unsuitable machine. Tags are not verified.
- Clone size is unknown before download. The second admission check limits the
  effect but cannot prevent all disk use.
- Missing stop, account or repository evidence can leave few eligible machines.
