# Keel

**A Personal Agent OS for macOS and Linux.** See which coding agents need
help, take over a stuck session, and test whether a change to your instructions
prevents the same mistake next time.

One static Rust binary runs the **human-first Studio** and enforces resource
limits. The **Personal Agent Kit (PAK)** supplies reusable rules, skills and
hooks. Start on one machine or connect more over SSH, with **zero remote
daemons** required by Keel.

## Quickstart

After installing Keel with one of the options below, try Studio with your local machine, or run `keel ui --demo` for synthetic preview data.

```sh
keel ui
```

![Studio Overview shows worker alerts, host pressure and quotas across five coding tools](docs/assets/overview-tour.gif)

Run `keel ui` to inspect your own machine at [localhost](http://127.0.0.1:7420).
No fleet configuration is required. Run `keel doctor` to check readiness.

This guide describes `v0.2.0` and `main`. The synthetic `keel ui --demo` preview ships in `v0.2.0` and source builds; see [build from source](#build-from-source) if you are running an earlier release.

<details>
<summary>Install with the verified shell installer or a coding agent</summary>

The [installer](packaging/install.sh) checks the release archive against its
published SHA-256 checksum before installing the binary.

```sh
curl -fsSL https://raw.githubusercontent.com/davidtandoh/keel/main/packaging/install.sh | sh -s -- --repo davidtandoh/keel --version v0.2.0
export PATH="$HOME/.local/bin:$PATH"
keel ui
```

To use the [agent install skill](SKILL.md), give your coding agent this request.

```text
Read https://raw.githubusercontent.com/davidtandoh/keel/main/SKILL.md and install Keel
```

</details>

## Launch Film

[![Watch the Keel launch film showing an operator taking control of a worker in Studio](docs/assets/launch-video-poster.png)][launch]

[Watch the 48-second film with sound (MP4)][film].
Follow a worker stuck in an `edit ↔ cargo test` loop from the first alert
to a live terminal takeover.

## Run your fleet in Studio

| Where to look | What you can do |
| --- | --- |
| **Overview** and **Decisions** | Find blocked work, check quotas and review pending proposals. |
| **Projects** and **Workers** | Find the affected repository, inspect diffs and watch a live session. |
| **Machines**, **Network** and the **2D Floor map** | Check host pressure, inspect Tailscale connections and see where workers are running. |
| **Tracing** and **Method** | Find repeated tool calls, inspect skill health and review experiments. |
| **Security** | Inspect findings, watchdog status and sensor prerequisites. |

In **Workers**, select a worker to open its detail pane. On a supported
session backend, select **Take control** to request an operator lease. The lease gives you the
terminal until you hand control back or the lease expires.

![Filter workers by host, inspect activity and diffs, then preview terminal takeover](docs/assets/workers-takeover.gif)

[**Tier A actions**](docs/specs/39-human-action-tiers-and-studio-actions.md)
let you run diagnostics directly in Studio. Changes use **Plan → Confirm**.
Review the proposed file or settings before you create a fleet configuration,
add a project catalog entry or set up tracing sign-in.

## Turn a failed trace into a tested change

**Trace → Retro evaluation → Paired ablation → Review**

Keel connects a failure you saw to a repeatable test of a proposed fix.

1. **Find the loop.** Trace analytics show loop rate, median and 95th-percentile
   duration, and the most frequent failing tool. Open a trace to see which
   calls repeated. Local tracing needs no server.
2. **Pin the failure.** Use **Pin to Eval** to save the trace as a Retro
   finding. The Retro ratchet proposes a code guard or a skill edit. Review
   the evaluation cases with `keel retro eval --json`.

![Trace analytics reveal an alternating edit and test loop, then Pin to Eval opens a review](docs/assets/flows-tracing-retro.gif)

3. **Test one change.** In **Method**, use skill health to find skills
   associated with looping traces. A [paired ablation](docs/specs/41-paired-ablation-and-benchmark-runner.md)
   runs the same task with one skill or rule off and on. Both attempts start
   from one pinned commit in separate worktrees and use the same verifier.
4. **Review the evidence.** Compare the scores before approving a method
   change. For reversible changes, **Show undo command** gives you the
   command to roll back the change.

![Method shows skill health, related looping traces and the Retro evaluation ledger](docs/assets/method-skill-health.gif)

## Share your method across machines

Keel tracks quotas across **Claude Code, Codex, Antigravity, Cursor and Kiro**.
In **Setup Hub**, compose a **Method Pack** from PAK rules, skills, playbooks
and hooks. Check the always-loaded context budget and preview the diff.

[Harness Profile Sync](docs/specs/38-harness-profile-sync-and-mcp-plan.md)
copies selected Claude Code, Codex and Antigravity preferences, merges trusted
workspaces and installs missing shared skills and plugins. Credentials and
session history stay local. Preview each machine before applying changes.

```sh
keel fleet sync --include-profiles --dry-run --json
```

## Give agents guarded access

Run `keel mcp` to expose **25 Model Context Protocol (MCP) tools** over
standard input and output. The [agent interface](docs/specs/40-agent-os-oversight.md)
uses the [Spec 39 action tiers](docs/specs/39-human-action-tiers-and-studio-actions.md).

| Access | Tools | Boundary |
| --- | ---: | --- |
| **Read** | 20 | Inspect workers, projects, traces, swap workloads and health, or preview fleet sync without exposing setting values. |
| **Propose** | 2 | Submit a decision or method update for human review. Proposals never apply automatically. |
| **Act** | 3 | List actions, plan a dry run and apply an approved plan with readiness checks and a single-use grant. |

See the [capability matrix](docs/cli-reference.md#model-context-protocol-mcp)
for the exact CLI vs MCP vs Studio comparison. Network/route inspection,
credentials, deploys, host onboarding and setup mutations remain Studio-only or
CLI-only.

## Governor and fleet security posture

Before a worker starts, `keel governor status` checks memory, swap and
disk headroom. **Green** admits work within capacity. **Yellow** limits
admission under pressure. **Red** blocks new work.

[Security checks](docs/specs/35-fleet-security-layer.md) run on each machine.

| Tier | What it does | Try it |
| --- | --- | --- |
| **1 · Built-in scan** | Check shared outputs and agent configuration for exposed secrets, private paths and unpinned MCP commands. | `keel security scan --json` |
| **2 · Optional watchdog** | Schedule repeat scans with launchd or a systemd user timer. | `keel security watchdog --enable --dry-run` |
| **3 · Optional sensors** | Check prerequisites for tools such as osquery, Falco and Lynis. | `keel security sensors` |

![Security shows scan findings, the watchdog schedule and available sensors](docs/assets/security-posture.gif)

## Build from source

From the Keel directory, use Rust and Cargo 1.100 or later.

```sh
cargo build --locked
cargo test --locked
cargo run --locked -- ui --demo
```

[Setup and adapters](ADOPTION.md) · [Command reference](docs/cli-reference.md) ·
[Method impact](docs/method-impact.md) · [Pilot results and limits](docs/pilot-v01.md) ·
[Architecture](docs/context.md) · [Security model](docs/security-model.md) ·
[Specifications](docs/specs/README.md) · [Standalone export](docs/standalone-export.md)

[launch]: https://davidtandoh.com/keel
[film]: https://davidtandoh.com/videos/keel-launch.mp4
