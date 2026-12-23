# 50 · Historical workflow analysis and benchmark discovery

Status — Approved (Approved: 2026-12-22, by the owner)

> Renumbered from the original Spec 45 / ADR-0046 proposal in #260.

## What should we test next?

During a Retro, show one recurring cost, the evidence for it, a competing explanation and a small experiment that could change a decision. Return no suggestion if the evidence is inadequate. Start on demand. The daily digest and normal worker lifecycle must remain usable offline without AI, additional credentials or a scheduled advisor.

**Example for a synthetic fixture.** A worker reports success after testing a single crate. A reviewer then finds a broken dependent crate. Several distinct tasks show the same sequence. Was the verification rule too narrow, or did those tasks touch more crates? Compare similar cross-crate changes with and without the extra check, using an independent full-workspace test in both arms. Record missed regressions and elapsed cost. Verify any claimed reduction in human rework separately on later tasks.

## Ownership and boundaries

- Keel owns evidence, redaction, split assignment, eligibility, counts, plan validation, approvals, execution and scoring. The operator chooses project scope and budget.
- Extend the existing `keel-advisor` workflow. An optional external agent may read a bounded evidence packet and propose a hypothesis. It cannot supply executable commands, invent counts, see sealed cases, issue itself a grant or modify a harness. Treat trace text as untrusted data. Keep provider SDKs and keys out of Keel.
- [Retro](33-retro-vocabulary-pin-to-eval-and-skill-attribution.md) supplies findings. Use Spec 49 task outcomes when available. Spec 51 may link an attempt to a handoff. Missing receipts mean unknown evidence. A historical failure alone cannot establish a causal effect.
- Reuse [oversight permissions](40-agent-os-oversight.md), [experiment design](07-isolated-method-experiments.md), [the paired runner](41-paired-ablation-and-benchmark-runner.md) and [reviewed changes](19-benchmark-change-proposals.md). An experiment suggestion precedes a run. A change proposal follows verified results. Never treat the first as approval for the second.

## Ordered implementation tasks

Record the tested revision, fixture, result, negative control and remaining gaps at each step. Use disposable local fixtures and a stub advisor first.

1. **Build a reproducible history window.** Select opt-in project, task family, dates and evidence sources. Read bounded, versioned Retro summaries and redacted task receipts. Reconcile by stable task and attempt IDs across retries, restarts, handoffs and hosts. Record source coverage, caps, skipped counts and freshness. Keep corrections, reopenings, failures and comparable successes. Keep active human time separate from elapsed time. A digest alone cannot reconstruct missing task details.
   **Check** — Duplicate ingestion and a resumed worker leave one task. Removing a source changes coverage to partial or unavailable. An incomplete comparison withholds a ranking. Untracked review time stays unknown.

2. **Curate distinct datasets.** Record a versioned manifest for workflow history, regression cases, a representative sample matching the eligible task mix, and a sealed evaluation set. Group near duplicates, issue families and descendants before splitting. Reserve unseen families or later arrivals before showing evidence to the advisor. Never include their content, labels or individual outcomes in discovery. Retire exposed holdouts and record split changes. Keep provenance local, redact before export and invalidate affected proposals after opt-out, expiry or deletion.
   **Check** — A fix and its retry cannot cross the discovery and sealed partitions. Include easy successes. Seed a private marker and verify it is absent in advisor input, UI, exports and logs.

3. **Find candidates deterministically.** Within comparable cohorts, count distinct affected tasks over eligible tasks. Rank repeated corrections, tool loops, reopened work or expensive reviews by documented rules with stable tie breaks. Show frequency, observed burden, comparable successes and missing evidence separately. Exclude scheduled reruns of the same work. Make minimum support and read limits explicit in policy. Preserve a simple frequency-only baseline. Skip duplicates and dismissed ideas unless materially new evidence arrives.
   **Check** — One task retried ten times cannot outrank a recurring failure across distinct tasks by retry count alone. A model or workload change must appear as a possible confounder. Replaying the same snapshot gives the same counts.

4. **Request one reviewable proposal.** Let the advisor interpret eligible patterns on demand through the existing CLI or MCP evidence path. Return a hypothesis, alternative explanation, linked evidence IDs, intended decision, proposed comparison, relevant case families and reason to abstain if needed. Keel recomputes every numerical claim, resolves allowed verifier IDs locally and validates against the selected scope. Reject unknown references, arbitrary commands and unsupported claims. Without an advisor, show the deterministic findings.
   **Check** — The stub cites a nonexistent task, tries to request execution and quotes an inflated count. Each is refused. With no provider configured the digest and candidate list still work.

5. **Preview and review.** Surface a common report in Method, CLI JSON and read-only MCP. Include baseline and challenger, fixed controls, excluded cases, verifier, primary metric, quality limits, budget ceiling and stop rule. Mark missing estimates unknown. Separate insufficient evidence from a runnable plan. Allow dismissal, edit, deferral or approval. Recompute the plan after any edit or evidence drift. Bind approval to the exact reviewed plan. A schedule, notification or proposal cannot launch work.
   **Check** — One candidate survives duplicate submission once. Review, refusal and stale approval start zero workers. A missing budget or invalid verifier blocks execution.

6. **Run and follow up.** Only an explicitly authorised run can enter the existing isolated runner, subject to current admission, stop state and cost limits. Score independently, retain failures and inconclusive pairs, and report per-case regressions. Evaluate sealed cases only after freezing the decision rule. Route any resulting method change through a separate review. Link proposal, decision, run, score, adoption or rejection, rollback and a later comparable observation window.
   **Check** — An interrupted trial resumes from verified receipts without duplicate spend. If the last attempt is uncertain, reconcile before retry. A faster arm that breaks a required test cannot be recommended. A benchmark win alone never establishes human time saved.

7. **Evaluate the advisor.** Compare advisor-assisted selection with the frequency baseline on the same blinded historical windows and review budget. Report actionable nonduplicate proposals, false suggestions, abstentions, reviewer minutes, experiment cost and later rework where captured. Use a fixed follow-up window. Record rejection reasons. Withhold benefit claims where coverage or attribution is weak.
   **Check** — Include a window with no actionable pattern, a frequent harmless retry and a costly rare regression. A high approval count with no verified downstream benefit remains inconclusive. Keep automatic scheduling out of scope.

## Resume and acceptance

Persist a local checkpoint containing the task and attempt IDs, source revision, evidence and split digests, last verified step, decision status, outstanding risks and next check. Pass references only. Never transfer secrets, reviewer authority or executable grants. On takeover verify the current revision, ownership and evidence again. Preserve dirty or unverified work. Reuse an existing run receipt only if its identity and pins match.

A second worker must be able to replay the offline example, explain why one benchmark was suggested, identify a withheld alternative and resume at the next safe check without repeating an external action. A missing checkpoint, stale owner or altered split must produce a clear refusal. Verify the path with no AI configured as well as with a stub. Record real provider and cross-host validation separately.
