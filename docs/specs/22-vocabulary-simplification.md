# 22 · Simplify Keel vocabulary for first-time readers

Status — Implemented

Steps 1 and 2 shipped under ADR-0023. See the [current command names and
aliases](../cli-reference.md). Step 3 remains optional and deferred.

## Problem

Keel invents words that new readers meet before they see the product job
(hold new agent work when a machine is out of headroom). The coined set
appears in the README, CLI, `fleet.yaml`, Studio, and adoption docs at once.
The owner agreed the vocabulary puts people off and wants plain words on
first-session surfaces without needless schema churn.

## Goals

1. Prefer ordinary English in every first-session surface (README, `--help`,
   Studio chrome, Quick Start).
2. Keep one dictionary across docs, CLI, config, and UI.
3. Preserve existing manifests and scripts through aliases, warnings, and a
   documented migration.
4. Do not change admission, security, or dry-run invariants while renaming.

## Non-goals

- Renaming the product (`Keel`) or third-party tools (`tmux`, `herdr`, …).
- Rewriting historical ADR titles or merged PR subjects.
- Shipping the rename in the same change as this specification.

## First invocation

Bare `keel` displays a local dashboard and exits 0 even under pressure.
Use `keel run` for [enforced admission](20-host-housekeeping-and-yellow-admission.md#local-launch-contract).
The default build lists nine commands in `--help`, in order.

`init`, `status`, `run`, `workers`, `cleanup`, `decisions`, `ui`, `doctor`, `stop`.

Builds without Studio omit `ui`. Use `keel help-all` for the full public
catalog. All public commands retain individual help.

An explicit `--config` wins. To opt in to a default policy, install a
user-owned regular file at exactly one location.

- For nonempty `XDG_CONFIG_HOME`, check only `$XDG_CONFIG_HOME/keel/fleet.yaml`.
  Reject relative paths and parent traversal. Never fall back to HOME.
- For unset or empty `XDG_CONFIG_HOME`, check only `~/.config/keel/fleet.yaml`.

ADR-0002 prohibits home scanning. Never search other directories or load
`./fleet.yaml` implicitly. Reject symlinks, unsafe ownership and writable
paths that let other users replace the policy. Apply the same selection to
Studio, `mcp`, `watch`, `inspect`, `network` and `accounts`. If discovery,
ownership checks or parsing fail, bare `keel` and local `workers reap` warn
on stderr, recommend `keel doctor` and continue locally. An explicit bad
path remains an error. See the [CLI tests](../../tests/cli_day0_ux.rs).

Manifest serialization also uses neutral identifiers (`coordinator_checkout`,
`external-relay`, `coordinator-inbox`) with `serde(alias)` acceptance for
legacy spellings (`firstmate_checkout`, `grok-bot`, `firstmate-inbox`). See
ADR-0023.

## First-session command contract

- Bare `keel` recommends `keel init --write` when no config exists.
  `keel init` previews YAML. The user writer and `--output FILE --apply`
  print a confirmation and next command. Use `--json` for the full receipt.
- `keel status` shows the configured host state and labels optional tools.
  `keel doctor` reports invalid config in a failed `fleet_config` check,
  continues local checks without using rejected peers and exits nonzero.
  `keel decisions` prints each item's severity, ID, title, reason and available hint.
- `keel stop --resume` is a visible alias of `--clear`. Both reset all
  emergency flags. Active stops and exit 125 explain how to resume.
- Studio enables controls on loopback. Use `--read-only` to disable them.
  Watch starts read-only. **Reserve CLI control** reserves a lease for one
  operator. The lease alone does not enable browser input. Piped startup
  keeps the address on stdout and explains the mode on stderr.
- Bash, Zsh and Fish completions follow public commands and visible aliases.
  Stop completing Keel options at `--`. Keep terminal styling out of pipes
  and serialized output. Honor `NO_COLOR`.

[Day-0 checks](../../tests/cli_day0_ux.rs) cover help, recovery, output and
completions. [Admission checks](../../tests/admission_enforcement.rs) cover
the worker census and Studio report reuse. A launch always reads fresh pressure.
Only a zero Yellow worker limit permits admission to omit the worker count.
A fresh full Studio status can supply pressure evidence for the same manifest
for 15 seconds. Preserve coverage and bypass reuse on explicit refresh.

## Inventory

For each term: meaning today, proposed plain replacement, and primary
appearances (not every hit). Counts are approximate file hits under `keel/`
excluding build artifacts.

| Term | Meaning today | Proposed plain replacement | Where users meet it |
| --- | --- | --- | --- |
| `rung` | Deployment scale tier (1 laptop → 2 station → 3 fleet) | **setup level** (config key `setup_level`; prose "level 1/2/3") | Required `fleet.yaml` field (`schema/fleet-v2.json`); README "Modular Opt-In Rungs"; `keel onboard init --rung`; Studio strip `R{n}` (`ui-src/src/components/Strip.tsx`) |
| `glass` | Worker-facing UI adapter slot | **worker UI** (config `worker_ui`; avoid "glass") | `fleet.yaml` `glass.adapter`; README adapter table; `keel adapter check` slot name; Studio `vocab.ts` (today wrongly labeled "Session Backend") |
| `session_backend` | Pane/PTY multiplexer behind watch/takeover | **session manager** (config `session_manager`) | `fleet.yaml` `session_backend`; ADOPTION.md; Spec 01; CLI adapter list |
| `front_door` / `front-door` | Optional read-only chat/inbox relay (e.g. a chat relay) | **inbox relay** (prose/UI; optional alias `keel inbox`, config `inbox_relay` if keys ever migrate) | `fleet.yaml` `front_door`; CLI `keel front-door`; Studio "Front door"; security docs |
| `governor` | Host load + admission evaluator | **"machine readiness"** / **"load limit"** in prose and UI; **keep `keel governor`** and `keel_governor_status` (avoid "host guard") | CLI `keel governor`; Overview "Governor"; MCP `keel_governor_status`; README |
| `admission` / "Graduated Admission" | Allow / limit / hold new background work | **machine readiness** or **new-work policy** (green = ready, yellow = limit, red = hold) | Studio Overview label; Spec 15/20; router docs |
| `station` | Host profile for an always-on workstation (vs laptop/worker) | **workstation** in prose (optional profile alias later) | `keel init --profile station`; README Level 2; profiles |
| `method` | Portable instructions/skills pack and its Studio view | **skills** / **skill pack** (avoid "playbook" so it does not collide with engineering standards playbooks); "method pack" → **starter skill pack** (`keel-pack`) | CLI `keel method`; Studio Method view; README harness table; Spec 07/12 |
| `proposals` | Reviewed change drafts (benchmark/KB) before apply | **Keep `proposals`** (already plain English; avoid `keel changes`) | CLI `keel proposals`; Method → Proposals; Spec 19 |
| `housekeep` | Bounded disk/cache/lease cleanup | **cleanup** in prose/UI (optional thin alias `keel cleanup` for `housekeep`) | CLI `keel housekeep`; Studio "Housekeep"; Spec 20 |
| `harness` | Coding-agent CLI product (Codex, Claude Code, …) | **coding agent** in prose/UI (keep `harnesses:` in `fleet.yaml`) | README "Verified Harnesses"; Workers table column; `fleet.yaml` `harnesses` |
| Personal Software Factory | Internal product metaphor for the whole system | Drop from user copy; say **Keel** or **your agent machines** | CLI `about`; Homebrew `desc`; older design docs |
| Ops Console | Older name for Studio | **Studio** only | `keel ui --help` ("Ops Console") |
| `factory` | Project scope grouping repos/accounts | **project** in prose (`keel projects` already exists) | CLI `keel factory`; schema `factories` |
| `onboard` | Day-0 guided setup | **Keep `keel init`** as the single setup entry point (fold guided onboarding into `init`; do not add `keel setup`) | CLI `keel onboard`; docs/context.md |
| `backpass` | Offline skill-decay / knowledge candidate scan | **skill review** in prose/UI (optional thin alias `keel skill-review`) | CLI `keel backpass` |
| Ballast | Contingency brand if "Keel" collided | Keep out of README; archive note only | `README.md` packaging bullet |
| Workshop bench | Studio projects lab heading | **Projects** or **Bench** | `ui-src/src/views/Projects.tsx` |

Terms to **keep** (already plain enough or proper nouns): Studio, Green / Yellow /
Red, governor, proposals, init, worker, host, takeover, handback, dry-run,
fleet (optional: prefer "machines" in marketing prose), MCP, and third-party
names.

## Compatibility plan

### Recommended scope (UI, docs, `--help`, and thin CLI aliases)

1. Update Studio visible labels (`vocab.ts`, `Overview.tsx`), README/ADOPTION
   prose, `--help` `about` strings, and Homebrew `desc` first — zero schema
   bump required.
2. Fix the `glass` → "Session Backend" mislabeling as part of the first UI pass
   (`glass` → "Worker UI"; `session_backend` → "Session Manager"; `front_door`
   → "Inbox Relay").
3. Optionally add thin CLI aliases (`keel cleanup`, `keel inbox`,
   `keel skill-review`) while keeping canonical commands working without
   churning `governor`, `proposals`, or `init`.

### Config keys (`fleet.yaml`) — deferred unless adoption warrants it

Do **not** build a permanent `schema_version: "3"` dual-key engine on day zero
while `v0.1.0` adoption is still early. If coined keys (`rung`, `glass`,
`session_backend`, `front_door`) are renamed later:

1. Bump `schema_version` from `"2"` to `"3"` (or cut cleanly in a pre-1.0
   minor release if few external manifests exist).
2. If dual-reading is used: accept both old and new keys, let new keys win
   with a single warning, update `keel doctor` hints, and preview migrations via
   `keel config migrate --dry-run`.

### Docs

1. README and ADOPTION use only plain terms.
2. Specs/ADRs may mention old terms once as "formerly called …".
3. Update the hub glossary when Step 1 lands.

## Change order

| Step | Slice | Risk | Exit criteria |
| --- | --- | --- | --- |
| 0 | This spec + ADR accepted | None | Owner approval recorded |
| 1 | Studio + README + `--help` about strings + Homebrew `desc` (labels only) | Low | First viewport and Quick Start readable without coined words |
| 2 | Optional thin CLI aliases (`cleanup`, `inbox`, `skill-review`) + group advanced commands in `--help` | Low | Old scripts keep working; help highlights start-here commands |
| 3 | *(Optional / deferred)* `schema_version: "3"` dual-read keys for `rung`/`glass`/`session_backend`/`front_door` | Medium | Only if external v2 manifests warrant dual-read instead of a clean pre-1.0 cut |

## Acceptance criteria (for the future implementation PR)

1. A reader can finish Quick Start without meeting `rung`, `glass`, or
   `front_door`.
2. Existing `schema_version: "2"` manifests continue loading untouched in Step 1/2.
3. No personal estate identifiers enter docs or screenshots.
4. Admission semantics (green / yellow / red) remain unchanged.

## Alternatives considered

1. **Big-bang rename including config keys on day zero.** Rejected: breaks
   checked-in examples unnecessarily before docs/UI are fixed.
2. **Docs-only euphemisms while Studio keeps mislabels.** Rejected: Studio
   currently teaches "Session Backend" for `glass` and "Ops Console" in `<title>`.
3. **UI/docs/help first + optional thin CLI aliases, deferring `schema_version: "3"` machinery**
   (this spec). Preferred.

## Related records

- Decision: `ADR-0023` in the repository ADR directory (`adr/0023-simplify-keel-vocabulary.md`)
- Motivation and README pitch: `docs/keel-pre-promotion-review.md` in the full repository
- Prior art on public boundaries: [Spec 06](06-skill-evidence-and-public-release.md)
