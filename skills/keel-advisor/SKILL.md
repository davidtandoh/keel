---
name: keel-advisor
description: Review Keel fleet, skill, instruction, and knowledge evidence. Use for scheduled backpass or manual improvement triage that ends in proposals for human review.
---

# Advise with Keel

Use this workflow from Claude, Codex, Antigravity, Kiro, or a coordinator
`nightly-backpass` or weekly run.

1. Call `keel_advise` and `keel_decisions` using the configured Keel MCP
   server. If MCP is unavailable, run `keel advise --config <fleet.yaml> --json`
   and `keel decisions --config <fleet.yaml> --json` with the private manifest
   path. To skip SSH in `keel_advise`, pass `{"local_only": true}` or
   `--local-only`.
2. Start with `prioritized_recommendations` and open `keel_decisions` items
   (including urgent `keel_tracing` outages). Cite the packet fields, swap
   attribution causes (`tmpfs_bloat`, `cold_process_swap`, `active_pressure`),
   and counts that support each finding. Treat timeout and unavailable
   coverage, unknown swap, and omitted sample entries as gaps in evidence. MCP
   returns summary fields. Inspect private details locally only when the task
   requires them. If neither shows an actionable finding, report that and stop.
3. Route each supported finding to the smallest reviewable proposal.

| Finding | Proposal |
| --- | --- |
| Behavior, skill friction, dormant skills, or instruction drift | Draft a targeted edit to the method repository or skills. Treat dormancy as a review signal. If the edit changes a hook, run `keel replay hooks --fixture <sanitized-events.jsonl> --json` and check the decisions before opening an authorized, reviewable pull request. |
| Durable architectural fact or lesson | File an evidence-backed draft with `keel kb propose` using `--policy proposal-first` and the configured knowledge location. Refer existing proposals to the human reviewer by ID. |
| Fleet health, hardware pressure, or tool drift | Surface the observed pressure, possible contributors and probe coverage. A large tmpfs directory has unknown activity and reclaimability. Ask the operator to review the local diagnostics before deciding what action is warranted. |
| Account or quota evidence | Use the separate account workflow when the operator authorizes live checks. The diagnostic packet supplies no provider evidence. |

Keep this workflow proposal-only. Never merge or approve proposals
autonomously. Destructive cleanup, Tier-2 actions, and commands that install
or roll out changes require explicit owner approval and a separate execution
step. Keep private fleet details within the operating boundary. Never include
raw prompts, credential values, or unredacted receipts in a proposal.
