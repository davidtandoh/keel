# Spec 55: Personal Model Benchmarks v1

- **Linked ADR:** ADR-0056, which amends Specs 14 and 41 for this feature.
  ADR-0042 still governs the runner for everything else.
- **Status:** Approved
- **Approved:** 2026-12-22, by the owner
- **Date:** 2026-12-22
- **Amended:** 2026-12-22, by the owner, after the first proof run failed. The
  amendment covers under-specified tasks, the quick cost cap, and local checks
  and checking order. It also covers unseen helper symbols and immediate stops
  on harness quota exhaustion.
- **Amended (v2):** 2026-12-22, after the second proof run (Lane 0 v2) failed.
  This amendment requires file-path overlap for session matching, expands the
  under-specified filter to CLI flags, route paths, subprocess helpers and Rust
  `{...}` format strings, tightens quick candidate size to 120 non-test lines
  across 4 files, raises quick attempt and deadline limits to 120 s and 450 s,
  allows a read-only credential-free Cargo cache, and requires structural
  `rate_limit_event` parsing.
- **Numbering note:** Drafted as Spec 47. Renumbered to Spec 55 on 2026-12-22,
  because an open Context Hub proposal also claims 47.

## Problem

A new model ships. Public leaderboards rank it on other people's tasks, with
other people's prompts and tools. They cannot say whether it is better on your
code, with your rules and skills.

Keel can already plan, run and score a paired comparison. It cannot do so
without a hand-written suite, and four runner gaps stop a real harness from
completing a fair attempt.

**Product promise:** try a new model on three real tasks from your own work,
with your own setup, in about five minutes.

```text
your sessions + git ─▶ pick + check tasks ─▶ Suite ─▶ runner ─▶ scorer ─▶ verdict card
     (exists)               (NEW)          (exists) (extended) (extended)    (NEW)
```

*Takeaway: one new input stage and one new screen around the existing engine.*

| Term | Meaning |
| --- | --- |
| **Baseline** | The model you use most today |
| **Challenger** | The model you want to try |
| **Task** | One past change, replayed from the commit before it |
| **Hidden checks** | The tests from the original change. The agent never receives them |
| **Pair** | One baseline attempt and one challenger attempt on the same task |

## Existing Primitives Reused

| Need | Primitive on `origin/main` | Exact v1 delta |
| --- | --- | --- |
| Plan and pins | `benchmark.rs`: `Suite`, `Configuration`, `Plan`, `Command` | Add `Command::Try`; optional `profile` and `concurrency` on `Suite` |
| Case contract | `experiment_runner.rs`: `CaseRunnerSpec`, `RepoRef`, `VERIFIERS` | Add optional `hidden_checks`, `setup`, `challenger_command` |
| Execution | `experiment_runner.rs`: `Task::prepare`, `Attempt`, `execute`, `run_job` | Sealed checkout, current-setup mode, paired start, deadline, progress |
| Metrics | `experiment_runner.rs`: `Metrics::parse`, `Record` | Parse native harness streams; add tokens and observed model |
| Scoring | `benchmark/score.rs`: `compare`, `Report`, `Pairs`, `Timing` | Carry retries, tool calls and tokens; add the verdict |
| History | `sessions.rs`, `workspace_roots.rs`, `projects.rs` | Read model, directory and first request in the new curator |
| Pins | `ratchet.rs`: `TracePin`, `findings` | None. Match pins by digest (see [Selection](#selection)) |
| Harness commands | `schema.rs`: `Fleet::resolve_harness`; `probe.rs`: `local_executable` | One small benchmark adapter per supported harness |
| Background work | `jobs.rs`: `Kind`, `spawn`, `get`, `cancel` | Two job kinds, `progress.json`, and cancellation that reaches agents |
| Guarded actions | `actions.rs`: `catalog`, `action_meta`, plan and confirm | Add `benchmark.prepare` and `benchmark.run` |
| Evidence | `ui.rs`: `load_method_evidence`, `normalize_experiment` | Pass through the new score fields |
| Demo | `demo_seed.rs`: `seed_experiments`, `plan`, `confirm` | Add benchmark fixtures and a staged run |
| Studio | `Method.tsx`, `MethodEvidence.tsx`, `store.tsx` (`Pane`) | Add a fourth pane in a new `MethodBenchmarks.tsx` |

New Rust modules: `benchmark/curate.rs`, `benchmark/harness.rs` and
`benchmark/verdict.rs`. New crates: none.

`replay.rs` is not reused. It replays hook events, not coding sessions.

## Zero-Friction Setup and UX

### CLI

```text
$ keel benchmark try claude-opus-next

  Checking your tasks (no model calls)  3 ready, 2 spare

  claude-opus-next  vs  claude-opus-current  (62% of your last 30 days)
  Harness  claude, your current setup
  Tasks    1  Fix retry loop in queue worker    my-api    pinned, looped 4 times
           2  Reject expired tokens             my-api    retried twice
           3  Add pagination to export          my-repo
  Limits   6 attempts · about 6 min, 7m 30s at most · up to about $7.50
  Sends    code from my-api and my-repo to the claude provider

  Run it? [y/N]
```

| Flag | Default |
| --- | --- |
| `--against <model>` | Most-used model on that harness in the last 30 days |
| `--harness <name>` | See [Harness choice](#harness-choice) |
| `--thorough` | Off. Runs five tasks with three pairs each |
| `--apply` | Off. Skips the prompt, for scripts |
| `--demo` | Off. Prints simulated output, with no model calls or writes |
| `--json` | Off |

- Without a terminal and without `--apply`, print the preview and exit. This
  keeps the Spec 41 dry-run contract.
- Only the model name is required. Never ask the user to open or edit a suite.
- Pass an unknown model ID through to the harness. Existing label checks and
  the ban on `latest`-style aliases still apply.
- If one value cannot be inferred, ask one question. In a script, exit with the
  exact flag to add. Never switch provider because a sign-in failed.

### Harness choice

First match wins:

1. `--harness`.
2. The harness that already ran this model in local history.
3. A prefix match in one overridable fallback table in `benchmark/harness.rs`.
4. The baseline's harness.

When the two sides use different harnesses, `Suite::comparison()` already
returns `configuration`. Show **Compares model and harness together**.

### Studio

**Placement:** a fourth chip in **Method**, called **Benchmarks**. Spec 14
reserves this place. Keep component ablations in the existing
`ExperimentsSheet`. Add no top-level view.

| Moment | What the user sees |
| --- | --- |
| Before | One sentence, a challenger field, a prefilled baseline, three task rows with **Swap**, the limits line and one primary button |
| During | The same three rows with two columns. Each cell reads Waiting, Working, Passed, Failed, Cost limit or Timed out. Elapsed time and **Cancel** |
| After | A verdict sentence, a four-figure comparison, the three rows, and one next step |

The primary button reads **Check my tasks** until the tasks have been checked.
After that it reads **Run benchmark**. Checked tasks are cached, so a returning
user needs one click.

**Run benchmark** uses the existing plan and confirm endpoints. The card itself
is the review: it shows the tasks, repositories, provider, limits and spend.
On click, request a fresh plan. Confirm it only if its digest matches the card.
Otherwise refresh the card and start nothing.

```text
  Promising on your work
  claude-opus-next passed 3 of 3. claude-opus-current passed 2 of 3.

                         Passed   Time     Retries   Tokens
  claude-opus-current    2 / 3    1m 12s   3         412k
  claude-opus-next       3 / 3    0m 58s   1         298k

  Fix retry loop in queue worker      Failed    Passed
  Reject expired tokens               Passed    Passed
  Add pagination to export            Passed    Passed

  [ Run thorough check ]   Quick check: 3 tasks, 1 attempt each
```

**Visual rules**

- Follow the Quiet Craft tokens in the [design guide](../design.md).
- No coloured edge strips, drop shadows, charts, live logs or spinner walls.
- State every status with an icon and a word. Never rely on colour alone.
- Keep plan digests, file paths and the CLI command inside **Details**.
- Announce row changes through one polite live region. Respect reduced motion.
- Hide **Propose retirement** and the "ON vs OFF" wording on model comparisons.

### Cold start

| Starting state | Behaviour |
| --- | --- |
| Pins and sessions | Rank pinned sessions first |
| Sessions, no pins | Select automatically. Pinning is never required |
| Too few usable sessions, but local repositories | Fill the remaining places with recent commits that have tests, labelled **From repository history** |
| Fewer than three checked tasks | Show how many passed the check and the top rejection reasons. Do not run and do not pad |
| No supported harness signed in | Name the harness and its sign-in command |
| `--demo` | Show the simulated flow |

### Demo mode

- `keel ui --demo` and `keel benchmark try <model> --demo` need no account,
  network, repository or history.
- Fixtures use the production response shapes. They cover a promising result,
  a hold with one lost task, and an inconclusive result with unknown cost.
- Progress advances one step per status request, never by wall clock. The same
  request sequence gives byte-identical responses.
- Show **Demo · Simulated data** in every state. Keep the Spec 45
  `demo_simulated` provenance.

## Task Selection and Contract

### Selection

Selection makes no model calls. Ranking is deterministic. Check times vary by
machine, so record the order in which candidates were checked.

1. Read at most 256 recent sessions from the last 90 days, for supported
   harnesses. Skip any directory outside the configured workspace roots.
2. Find a commit made between the session's start and 30 minutes after its end.
   Skip merges. Require non-empty file-path overlap between the commit's changed
   files and files edited during the matched session. Skip mismatches as
   `no_file_overlap`.
3. Keep commits that change source and test files. For the quick profile, touch
   at most 4 files and change 5 to 120 lines outside the tests. For the
   thorough profile, touch at most 8 files and change 5 to 300 lines outside the
   tests.
4. Rank by these keys, in order:
   1. Pinned sessions.
   2. Real session prompts, before commit messages from repository history.
   3. Logic and unit tests, before tests that assert on-screen text or
      snapshots.
   4. Loops and retries.
   5. Recency.

   A pin matches when `sha256(trace_id)` equals the pin ID. A pin from a remote
   backend that has no local session is skipped.
5. Allow at most two tasks per repository when others are available. Count
   sessions that lead to the same commit once.
6. Apply the [under-specified task filter](#under-specified-task-filter) to each
   candidate before running its tests.
7. Check the remaining candidates in rank order. Stop at five checked tasks, 12
   candidates or 120 seconds. Candidates that the filter rejects do not count
   towards the 12, but their time counts towards the 120 seconds.
8. After two consecutive Rust checks that each exceed 12 seconds, move the
   remaining Rust candidates behind every other test kind. Keep rank order
   within each group.

Freeze the selection before either model runs. Never write automatic
candidates to the Retro ledger. A pin records a person's choice.

### Mapping to the existing contract

| Field | Value |
| --- | --- |
| `Pin.id` | Stable label from repository and short commit |
| `Pin.sha256` | Digest of prompt, start commit, hidden checks, verifier and limits |
| `repo_ref` | Local repository and the **parent** of the original commit |
| `prompt` | First substantive user request, at most 4,000 characters. For repository history, the commit message |
| `verifier` | Targeted, offline argv that runs only the hidden test files |
| `hidden_checks` | `{commit, paths}`. Content is read from Git by commit, never copied into the suite |
| `setup` | `current`. Absent means today's isolated behaviour |
| `effort_policy_sha256` | Digest of the user's setup, the same on both sides of a same-harness run |
| `harness_build` | Observed harness name and version |

Both sides receive the same fixed line before the prompt: "Make the change
described below. Tests you cannot see will check the result."

Verifier detection covers `pytest` files, Rust integration tests under
`tests/`, Go package tests, and Vitest or Jest files. Skip anything else.
Rust unit tests inside a changed source file cannot be hidden, so skip those.

Write suites to `<state>/benchmark-suites/` and check results to
`<state>/benchmark-tasks/`, with private permissions. Studio scans
`<state>/benchmarks/` for scorecards, so keep inputs out of it.

### Under-specified task filter

A hidden test can require exact wording that the request never gives. A correct
change with different wording then fails. The before-and-after check cannot
detect this, because the original change always contains the wording.

Before running any tests, and without a model call:

1. Collect the string literals inside assertions that the original commit adds
   to the hidden tests. Include on-screen text queries, text patterns and
   snapshots. Also inspect CLI `--flag` strings, route paths, and subprocess
   helper strings (including inline script assertions) in added test code. For
   a JavaScript template string or a Rust `assert!` or `format!` string with
   `{...}` placeholders, use its fixed literal parts.
2. Search for each literal in the task prompt and in the tracked files of the
   start commit. Collapse whitespace, but keep letter case.
3. If any literal is absent from both, reject the task as `under_specified`.
   Show the first missing literal in **Details**.
4. Inspect symbols referenced by added hidden test lines, including imported
   names, function and method calls, classes, and attributes. Reject a newly
   introduced symbol that is absent from both the task prompt and the start
   commit as `under_specified`. Include private helpers such as
   `module._helper()` and `obj._attr`, and definitions added by the non-test
   diff. Show the first unseen symbol and its test location in **Details**.
5. If the filter cannot read an assertion or symbol reference, reject the task
   as `under_specified`.

The filter is strict on purpose. A wrong rejection loses one candidate. A wrong
acceptance spends money on a task that neither model can pass. The filter does
not detect other missing requirements, such as an unstated number or API name.

### Check before spending

A task is ready only when it passes the under-specified task filter and all of
these hold, twice in a row:

- The hidden checks **fail** on the start commit.
- They **pass** on the original commit.
- Each run finishes within 12 seconds. The verifier limit during a benchmark run
  is 20 seconds.

Stop a check at its first run that exceeds 12 seconds, and reject the task as
`too_slow`. When the 120 seconds end, stop the active check and discard it. Do
not wait for it to finish.

Checking runs the repository's own tests in a scratch directory. It is
therefore a user-started action, never a side effect of opening a page. Cache
the outcome by task digest and verifier version.

Fresh checkouts lack installed dependencies. When the lockfile matches the
current checkout, make a copy-on-write clone of `node_modules` or `target`.
Never copy without that filesystem support. Never install packages or use the
network. If a task still cannot run, reject it as `dependencies_missing`.

### Leakage and tampering guards

| Risk | Guard |
| --- | --- |
| The fix is in Git history | Create a new repository and fetch only the start commit at depth 1. Then delete `FETCH_HEAD`, which records the source path. Configure no remote |
| The agent edits its own tests | Write hidden checks after the agent exits, then run the verifier |
| The agent changes test configuration | Reject as `verifier_changed` when the attempt changes a test runner file that the original change did not touch |
| The session itself leaks | Never include assistant messages, patches or later turns in the prompt |
| Runs feed future selection | Disable session saving in both harnesses |

`git archive` is not used. It applies `export-ignore` rules, which can drop
tracked files that the task needs.

The current worktree path stays unchanged for existing suites. A sealed
checkout applies only when `hidden_checks` is present.

This is not a sandbox against a hostile agent. The original repository stays on
disk and readable. Say so in **Details**.

### Limits

| | Quick (default) | Thorough |
| --- | ---: | ---: |
| Tasks × pairs × sides | 3 × 1 × 2 = 6 | up to 5 × 3 × 2 = 30 |
| Agent limit per attempt | 120 s | 300 s |
| Verifier limit | 20 s | 60 s |
| Cost cap per attempt, at list price | $1.25 | $1.00 |
| Cost ceiling per run, at list price | $7.50 | up to $30.00 |
| Deadline, sides together | 7m 30s (450 s) | 91 min |

- **Deadline** = pairs in the run × (agent + verifier limit) + 30 seconds for
  cleanup. Task checking is separate, model-free and capped at 120 seconds.
- Run both sides of a pair together, and only one pair at a time. Both sides
  then face the same machine load.
- Under an admitted `YELLOW` governor state, plan `concurrency: 1`. This
  doubles the run time, so show the longer estimate before confirmation.
- Check the kill switch, governor and budget before each pair. Reserve both
  sides' ceilings first. Start no pair that cannot finish before the deadline.
- Both sides always get the same cost cap, whatever each model costs.
- Label the cost limit **enforced** only when the harness enforces it. For
  other harnesses, show "Time-limited. This harness does not cap cost."
- Show cost as a list-price figure. On a subscription, it is not a bill.
- The $1.00 thorough cap is unchanged and is now below the quick cap. Settle it
  with the owner before the first thorough run.
- Keel's own resource budget: candidate listing under 2 seconds, at most 64 MiB
  resident memory outside child processes, and responses of at most 64 KiB.
  In the second proof run, candidate listing measured about 6.4 seconds across
  local repositories, so the Rust implementation must tighten scanning to meet
  the 2-second target.

### When the harness exhausts its quota

Stop the run immediately when a harness reports subscription quota or rate-limit
exhaustion. Evidence includes a `rate_limit_event` whose
`rate_limit_info.status` equals `"rejected"`, `<synthetic>` model output
accompanied by an error or no useful work, and quota or rate-limit error text
such as a five-hour limit message. Inspect `rate_limit_info.status` structurally.
Never substring-match `"rejected"`, which collides with
`"overageStatus": "rejected"` inside `"allowed"` events. Start no remaining
side or pair. Stop any side already running and keep the evidence collected so
far.

Record `stop_reason = "quota_exhausted"`, `quota_reset_at` when reported, and
the reported rate-limit type in the run receipt and report. Keep an unknown
reset time explicit. Mark the run incomplete and its verdict inconclusive.
Do not retry or wait for the reset inside the benchmark run.

### When an attempt reaches the cost cap

**Rule: a cost-cap stop is a graded failure with its own label. It does not make
the pair invalid.** The model did not finish the task within the stated limit.

| How the attempt ended | `outcome` | `failure` | Graded | Pair can be valid |
| --- | --- | --- | --- | --- |
| Hidden checks failed | `rejected` | `verifier_failed` | Yes, failed | Yes |
| Harness reports a cost-cap stop | `rejected` | `cost_cap` | Yes, failed | Yes |
| Agent time limit reached | `timeout` | `timeout` | No | No |
| Any other non-zero agent exit | `infrastructure_error` | `agent_error` | No | No |

- **Change to the runner:** `experiment_runner.rs` records every non-zero agent
  exit as `infrastructure_error` today. Add `cost_cap` to `Failure`. Use it only
  for suites with a `quick` or `thorough` profile. All other suites keep the
  current rule.
- **Detection:** the harness adapter must read an explicit cost-cap stop reason
  from the harness stream. Never infer `cost_cap` from the exit code or the
  cost figure.
- **Grading:** do not run the hidden checks after a cost-cap stop. The attempt
  has failed, even if its partial change would pass.
- **Uneven enforcement:** if only one side's harness enforces the cap, record its
  cost-cap stop as `infrastructure_error` with `cost_cap`. The attempt is then
  ungraded, because the two sides did not face the same limit.
- **Display:** show **Cost limit** in the task row, never a plain **Failed**.
  Show the number of cost-cap stops beside the verdict.
- **Accounting:** the cap is soft, because a harness can stop only after a
  response has been charged. Charge the reported cost, even above the cap. If
  the cost is unknown, charge the full cap.
- **Run ceiling:** this is a separate limit. If the remaining ceiling cannot
  cover both sides of the next pair, start no more pairs and stop with
  `spend_ceiling_reached`. That run stopped early, so it is `inconclusive`. If
  the ceiling is passed only after the last planned pair, the run is complete.

## Execution, Scoring and Verdicts

### Current-setup mode

Spec 41 removes the user's setup because it isolates one component. This
feature keeps the setup, because "your rules and skills" is what it measures.

- Start the agent with an empty environment plus an allowlist: `PATH`, `HOME`,
  user and locale variables, the harness's config directory variable, and its
  documented API key variable when set. Show which sign-in type applies.
- Never copy credentials. The **verifier** keeps today's isolated environment
  and receives none of them. For Rust offline checks, a read-only,
  credential-free Cargo cache (excluding `credentials.toml`) may be exposed so
  `cargo test --offline` works under an empty scratch `HOME`.
- Disable MCP servers, which can act on real services.
- Allow file edits and [local checks](#local-checks). Never use a full permission
  bypass.
- Digest the setup before and after the run. If it changed, the result is
  inconclusive.
- State in **Details** that the user's own hooks still run.

### Local checks

Agents must be able to test their own work. Refused test commands waste turns
and cost, and they measure the permission list instead of the model.

| Kind | Allowed commands |
| --- | --- |
| Python | `pytest`, `python -m pytest`, `python -m unittest`, and the `python3` forms |
| JavaScript and TypeScript | `vitest`, `jest`, `tsc`, `npm test`, `npm run <script>`, and installed tools through `npx --no-install` or `node_modules/.bin/` |
| Rust | `cargo test`, `cargo check` |
| Go | `go test` |

- Accept normal arguments, such as flags, file paths and test filters.
- Accept `cd <directory> && <command>` when the directory is inside the attempt's
  checkout.
- Accept compound commands (`&&`, `||`, `;` and pipes) when every part is
  allowed. Also allow read-only output filters, such as `head`, `tail` and
  `grep`. One part that is not allowed refuses the whole command.
- Do not allow package installs, publishing or `git push`.
- For Rust checks run under an empty scratch `HOME`, expose only a read-only,
  credential-free Cargo cache (excluding `credentials.toml`) so
  `cargo test --offline` resolves already-fetched crates without network access
  or credentials.
- Give both sides the same list. Keep it in one overridable table in
  `benchmark/harness.rs`.
- Record the number of refused commands per attempt, and show it in **Details**.

These commands run the repository's own code, so the list is not a security
boundary. Hidden checks stay absent until the agent exits.

### Harness adapters

v1 supports `claude` and `codex`. Each adapter owns its argv, its stream parser
and its capability flags. Unknown stream events are ignored. Missing figures
stay unknown.

| Capability | `claude` | `codex` |
| --- | --- | --- |
| No saved session | `--no-session-persistence` | `--ephemeral` |
| Edit policy | `--permission-mode acceptEdits` | `--sandbox workspace-write` |
| Local checks | `--allowedTools`, one rule per command form | Run inside the `workspace-write` sandbox. Prove during the proof gate |
| MCP off | `--strict-mcp-config` | Prove during the [proof gate](#before-implementation) |
| Spend cap | `--max-budget-usd` | None found in `exec --help` |

Check these flags against the installed version at preparation time. Do not
copy the `codex` arguments in `jobs.rs`: they include `--full-auto`, which
`codex-cli` 0.177.4 rejects.

In the `claude` stream adapter, parse `rate_limit_event` structurally and treat
it as quota exhaustion only when `rate_limit_info.status == "rejected"`. Never
substring-match `"rejected"`, because `"allowed"` events can carry
`"overageStatus": "rejected"`.

Record the requested model and the model the harness reports. On a mismatch,
omit `observed_config_sha256`, so the existing scorer marks the attempt
unverified. If the harness reports no model, show **Model as requested, not
confirmed**.

### Score fields

- Add optional `retries`, `tool_calls` and `tokens` to `Attempt` and `Arm`.
- Add optional `failure` to `Attempt` and an optional `cost_capped` count to
  `Arm`, so the scorecard can separate cost-cap stops from failed checks.
- Show agent time and verifier time separately. Do not merge first-useful time
  with completion time.
- Show a harness's own cost figure as reported. Unknown cost is never zero.
- Omit every new field when unset. Existing plan, score and proposal digests
  must stay byte-identical.

### Verdict rules

Compute the verdict in `benchmark/verdict.rs`. The CLI and Studio only render
it. The API has three values: `upgrade`, `hold` and `inconclusive`. A reason
code selects the headline. The rules carry a version, so later changes cannot
silently reinterpret old results.

A pair is **valid** when both sides were graded. A `cost_cap` attempt with outcome
`rejected` is graded as failed. See
[the cost-cap rule](#when-an-attempt-reaches-the-cost-cap). A task is **informative** when
at least one side passed it. "Clearly cheaper to run" means at least 20% lower
median time or tokens over pairs that both sides passed, with neither known
figure 20% worse.

Apply the first matching row.

| # | Quick check | Verdict | Headline |
| --- | --- | --- | --- |
| 1 | Setup changed, identity mismatch, or run stopped early | `inconclusive` | Could not compare |
| 2 | Fewer than 3 valid pairs, or fewer than 2 informative tasks | `inconclusive` | Not enough evidence |
| 3 | More tasks lost than won | `hold` | Hold your current model |
| 4 | At least one won and none lost | `inconclusive` (`promising`) | Promising on your work |
| 5 | None won or lost, and clearly cheaper to run | `inconclusive` (`promising`) | Same results, less effort |
| 6 | Anything else | `inconclusive` | No clear difference |

| # | Thorough check | Verdict | Headline |
| --- | --- | --- | --- |
| 1 | Setup changed, identity mismatch, or any pair not valid | `inconclusive` | Could not compare |
| 2 | Fewer than 3 informative tasks | `inconclusive` | Not enough evidence |
| 3 | Any critical failure by the challenger, or more pairs lost than won | `hold` | Hold your current model |
| 4 | No task regressed, and at least 2 tasks improved | `upgrade` | Upgrade for work like this |
| 5 | No task regressed or improved, and clearly cheaper to run | `upgrade` | Same results, less effort |
| 6 | No task regressed or improved | `hold` | No reason to switch |
| 7 | Anything else | `inconclusive` | Mixed results |

### Statistical honesty

- **A quick check never returns `upgrade`.** If two models are equally good and
  one wins each of three decided tasks by chance, a clean sweep for the
  challenger still happens one time in eight.
- These are practical thresholds, not significance tests. Say so in **Details**.
- A thorough check is a new plan. Never pool its attempts with a quick check.
- Repeated attempts on one task are not independent tasks. Always show the task
  count beside the attempt count.
- Selection has a bias: the baseline may have written the original change.
  Disclose it, and always rerun the baseline.
- A result covers these tasks and this setup. Spec 41 ablations answer a
  different question: does one skill or rule earn its place?
- A verdict changes no configuration. Spec 19 proposals must reject quick
  suites, and v1 sets `can_propose: false` on both profiles.

## Studio API and Actions

| Interface | Contract |
| --- | --- |
| `GET /api/benchmarks` | Read only. Harnesses, inferred baseline, candidate and checked tasks, limits and active job. Runs no repository code |
| `benchmark.prepare` | Preview tier. Starts a `BenchmarkPrepare` job. Runs local tests only |
| `benchmark.run` | Confirm tier. Binds the suite ID and `plan_sha256`, then starts a `BenchmarkRun` job and returns its ID at once |
| `GET /api/jobs/{id}` | Existing. Adds bounded `progress` from `progress.json` |
| `POST /api/jobs/{id}/cancel` | Existing. Must also stop agents and remove scratch files |
| `GET /api/method-evidence` | Existing. Adds verdict, reason, profile, per-task results, retries and tokens |

**Cancellation needs work.** `run_bounded` puts each agent in its own process
group, while `jobs::cancel` signals only the job's group. A cancelled run could
leave agents working. Record active groups with the job and stop them all.

Give each new job kind a timeout from its plan deadline. Write progress after
every finished attempt, so an interrupted run keeps the evidence already paid
for. The shared `ExecutionContext` closures must become `Sync` for paired runs.

`experiment.run` stays as it is for hand-written descriptors.

**Components:** `MethodBenchmarks.tsx` holds the pane. Reuse `Pill`, `InfoTip`,
`Banner`, `BrandMark` and the Spec 45 percentage helpers. Gate both actions on
`/api/actions`. Show **Local host** when more than one host is configured.

### Video readiness

- The before, during and after states fit a 1440×900 window without scrolling.
- The verdict sentence is readable on its own in a still frame.
- The layout does not shift between states.
- The demo gives the same frames on every recording, in light and dark themes.
- The simulated-data label is visible in every frame.

## Scope

| Ships in v1 | Deferred, and why |
| --- | --- |
| One challenger against one baseline | Three or more models: multiplies cost and clutters the screen |
| `claude` and `codex` | Other harnesses: headless metrics are unproven |
| Tasks with tests | Model-graded tasks: adds cost and bias |
| Automatic selection from local history | Workflow analysis and advisors: owned by parked Spec 50 |
| Quick and thorough checks | Always-on checks and new-model alerts |
| Local host | Runs across machines: already a Spec 41 non-goal |
| Verdict only | Switching the default model automatically: needs its own approval |
| Copy-on-write dependencies | Package installs and containers |
| Private results | Public sharing and leaderboards: exposes private code |

## Before Implementation

1. **Settle the number.** Done on 2026-12-22: Spec 55.
2. **Write the amending ADR.** Done on 2026-12-22: ADR-0056 covers a labelled
   recommendation (Spec 14 says not to prescribe a winner), current-setup mode
   (Spec 41 requires isolation), and one-pair quick suites (Spec 14 requires
   three).
3. **Get owner approval.** Done on 2026-12-22. Run
   `python3 scripts/check_keel_records.py --before 55` from the infra root
   before the first implementation edit.
4. **Pass the proof gate.** Passed on 2026-12-23 (Lane 0 v7). With approved
   spend, the proof run took local history through selection, checking and one
   quick run on two real models (`claude-opus-5-5` vs `claude-opus-5-6`) inside
   every pass criterion.

The first run, on 2026-12-22, failed. Selection, sealed history and the deadline
worked, but no attempt passed its hidden checks.

| Finding | Amendment |
| --- | --- |
| All three tasks required wording that neither the prompt nor the start commit contained | [Under-specified task filter](#under-specified-task-filter) |
| Two of six attempts stopped at the $0.50 cap, which left one valid pair | $1.25 quick cap and [the cost-cap rule](#when-an-attempt-reaches-the-cost-cap) |
| 32 agent commands were refused, including compound commands, `tsc` and `npm` | [Local checks](#local-checks) |
| Five slow Rust candidates used 82 of the 120 seconds | Rust candidates move back after two slow checks |
| A hidden test called a newly introduced helper absent from the prompt and parent | Reject unseen symbols before checking |
| Harness quota exhaustion left no useful model work | Stop immediately and record an incomplete run with the reset time |

Before the rerun, apply the filter to the tasks that the first run checked. This
needs no model calls and shows how many tasks remain. The rerun needs its own
spend approval.

The second proof run (Lane 0 v2), on 2026-12-22, also failed. Checking cleared
5 tasks in 74.9 s (3rd checked at 34.8 s; 10 check attempts, 50% pass rate),
with 5 `under_specified`, 4 `dependencies_missing`, and 1 `orig_failed`.
Candidate listing took 6.4 s against the 2 s target budget. Stage 2 ran in
213.1 s of the 360 s deadline with $4.83 accounted ($4.8263 of the $7.50
ceiling), producing 2 of 3 valid pairs and 0 of 2 informative tasks.

| Finding (Lane 0 v2) | Amendment |
| --- | --- |
| Pair 1 matched a session running in the same worktree solely by timestamp, producing an unrelated prompt | Require non-empty file-path overlap between commit files and files edited during the session ([Selection](#selection)) |
| Pairs 2 and 3 failed on non-assert CLI flag (`--log-file`) and inline subprocess assertion strings not checked by the filter | Inspect CLI `--flag` strings, route paths, and subprocess helper strings in added test code, and split Rust `{...}` format strings into fixed parts ([Under-specified task filter](#under-specified-task-filter)) |
| A 204-line, 6-file commit timed out on one side at 90 s (challenger 90.4 s; baseline 75.0 s) | Tighten quick candidate size to 120 non-test lines across 4 files and raise quick limits to 120 s per attempt and 450 s deadline ([Selection](#selection), [Limits](#limits)) |
| `cargo test --offline` failed under an empty scratch `HOME` with no Cargo cache | Allow a read-only, credential-free Cargo cache excluding `credentials.toml` ([Local checks](#local-checks), [Current-setup mode](#current-setup-mode)) |
| `"allowed"` Claude `rate_limit_event` objects include `"overageStatus": "rejected"`, risking false stops on substring matching | Check `rate_limit_info.status == "rejected"` structurally ([Harness adapters](#harness-adapters), [When the harness exhausts its quota](#when-the-harness-exhausts-its-quota)) |
| Candidate listing took 6.4 s against the 2 s budget | Record the gap in [Limits](#limits) and tighten scanning in implementation |

Before a third live run, re-run Stage 1 (`--dry-run`, no model calls) with these
amendments and confirm candidate prompt quality.

Proof gate pass criteria: at least 3 checked tasks within the 120-second checking
limit, at least 3 valid pairs, at least 2 informative tasks, and completion
inside the deadline. Cost-cap stops now count towards valid pairs, so the
informative-task criterion stops a run in which nothing passes from clearing the
gate. If it fails, revise the limits or selection
rules here first. Build no Studio work until it passes.

**Lane 0 v7 proof gate result (2026-12-23): PASS.**

| Metric | Observed | Gate / Budget |
| --- | ---: | ---: |
| Checked tasks (Stage 1) | 4 | >= 3 |
| Time to 3rd checked task | 29.464 s | <= 120 s |
| Total checking time | 120.721 s | 120 s (stopped active check at deadline) |
| Check attempts / pass rate | 16 / 25% | Recorded |
| `under_specified` rejections | 16 (10 literal, 5 unseen symbol, 1 expression) | Recorded |
| `dependencies_missing` / `too_slow` / `orig_failed` | 7 / 3 / 1 | Recorded |
| Candidate listing time | 10.286 s | 2 s target (tighten in Rust) |
| Valid pairs (Stage 2) | 3 / 3 | >= 3 |
| Informative tasks | 3 / 3 | >= 2 |
| Timeouts / cost-cap stops / both-failed | 0 / 0 / 0 | Recorded |
| Refused commands | 6 (2 baseline, 4 challenger) | Recorded |
| Total spend (list-price equivalent) | $3.7569 | $7.50 ceiling |
| Total run time | 224.713 s | 630.0 s deadline |
| Five-hour quota remaining | 87% -> 85% | No quota exhaustion |
| Verdict | `hold` (`more_lost_than_won`) | Headline: "Hold your current model" |

Note: both sides confirmed matching observed model identity and passed every
sealed-checkout check (`FETCH_HEAD` deleted, original commit absent, single
parent commit in history, no remote, no source path in Git metadata).

## Acceptance Criteria

- **AC-1 (Zero config):** With history and one signed-in harness,
  `keel benchmark try <model>` reaches the prompt with no other input or file.
- **AC-2 (Preview safety):** Without confirmation, no model process starts.
  `GET /api/benchmarks` starts no repository code.
- **AC-3 (Sealed history):** In an attempt, the original commit object is
  absent, `git log --all` shows only the start commit, and no Git metadata names
  the source repository.
- **AC-4 (Protected checks):** An agent that edits or deletes the tests cannot
  pass by doing so. Hidden files are absent until it exits.
- **AC-5 (Checked tasks):** Tasks that are flaky, slow, already passing,
  under-specified or missing dependencies are rejected with a stated reason. The
  under-specified filter runs no repository code and makes no model calls.
- **AC-6 (Credentials):** No credential reaches the verifier, scratch files,
  suites, receipts or logs.
- **AC-7 (Limits):** The deadline, budget, kill switch and `RED` state each stop
  new pairs and keep finished evidence. A cost-cap stop follows every row and
  rule in the cost-cap section, including uneven enforcement.
- **AC-8 (Cancel):** After cancellation, no agent process or scratch directory
  remains.
- **AC-9 (Verdicts):** A table test covers every verdict row. No quick input can
  return `upgrade`.
- **AC-10 (Compatibility):** Existing suites, plan digests, score digests and
  Spec 41 tests are unchanged. One pair is accepted only with the quick profile.
  Without a profile, a non-zero agent exit is still `infrastructure_error`.
- **AC-11 (Honest gaps):** Unknown cost, tokens and model identity read as
  unknown in the CLI, API and Studio.
- **AC-12 (Demo):** The same request sequence gives identical responses with an
  empty home and no network.
- **AC-13 (Studio):** The pane works by keyboard, in both themes and at phone
  width, with no coloured edge strips.
- **AC-14 (Generic):** No personal names, hosts, repositories or paths appear in
  code, fixtures, tests or screenshots.
- **AC-15 (Local checks):** Every command form in the local checks table runs
  without refusal, alone, after `cd`, and in an allowed compound command. A
  compound command with one part that is not allowed is refused.
- **AC-16 (Checking order):** After two consecutive slow Rust checks, the next
  check uses another test kind when one is available. Checking stops at 120
  seconds, even during a check.

## Verification Plan

Rust tests use stub harness binaries, temporary repositories and no network.
Extend `benchmark.rs`, `spec41_experiment_runner.rs`, `spec33_retro_ratchet.rs`
and `spec36_method_pack_demo.rs`. Add `spec55_personal_benchmarks.rs`.

From `keel/`:

```sh
python3 -B scripts/check_generics.py
python3 -B scripts/check_markdown_links.py
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
bash scripts/verify-public-ready.sh
```

From `keel/ui-src/`:

```sh
pnpm lint
pnpm typecheck
pnpm test --run
pnpm build
pnpm test:visual
```

Playwright captures the before, during and after states at 1440×900 in both
themes, plus one phone-width view, from `keel ui --demo`.

Automated tests cannot prove a real harness works. Before release, record one
live quick run per supported harness, with separate spend approval.
