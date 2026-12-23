//! Pair against planned slots, including those missing from the supplied file.
use super::{Configuration, Plan, Side, digest, reject_secrets};
use crate::experiment::MAX_SAFE_INTEGER;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Write};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Results {
    version: u8,
    plan_sha256: String,
    attempts: Vec<Attempt>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Accepted,
    Rejected,
    CriticalFailure,
    Timeout,
    InfrastructureError,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    case: String,
    pair: u8,
    side: Side,
    observed_case_sha256: Option<String>,
    observed_config_sha256: Option<String>,
    outcome: Outcome,
    #[serde(default)]
    failure: Option<String>,
    elapsed_ms: u32,
    first_useful_ms: Option<u32>,
    cost_microdollars: Option<u64>,
    #[serde(default)]
    retries: Option<u32>,
    #[serde(default)]
    tool_calls: Option<u32>,
    #[serde(default)]
    tokens: Option<u64>,
}

#[derive(Clone, Copy)]
struct Slot<'a> {
    record: Option<&'a Attempt>,
    matched: bool,
}

impl<'a> Slot<'a> {
    fn new(record: Option<&'a Attempt>, case: &str, config: &str) -> Self {
        let matched = record.is_some_and(|a| {
            a.observed_case_sha256.as_deref() == Some(case)
                && a.observed_config_sha256.as_deref() == Some(config)
        });
        Self { record, matched }
    }

    fn grade(self) -> Option<bool> {
        match &self.record.filter(|_| self.matched)?.outcome {
            Outcome::Accepted => Some(true),
            Outcome::Rejected | Outcome::CriticalFailure => Some(false),
            Outcome::Timeout | Outcome::InfrastructureError => None,
        }
    }
}

#[derive(Default, Serialize)]
struct Arm {
    planned: usize,
    accepted: usize,
    rejected: usize,
    critical_failures: usize,
    timeouts: usize,
    infrastructure_errors: usize,
    missing: usize,
    unverified: usize,
    over_budget: usize,
    unpriced: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_capped: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retries: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<u64>,
    #[serde(skip)]
    known_spend: u64,
    worst_elapsed_ms: Option<u32>,
    total_microdollars: Option<u64>,
    microdollars_per_acceptance: Option<f64>,
}

impl Arm {
    fn record(&mut self, slot: Slot<'_>, cap: u64) -> Result<()> {
        self.planned += 1;
        let Some(a) = slot.record else {
            self.missing += 1;
            return Ok(());
        };
        self.worst_elapsed_ms = self.worst_elapsed_ms.max(Some(a.elapsed_ms));
        if !slot.matched {
            self.unverified += 1;
        }
        if a.failure.as_deref() == Some("cost_cap") {
            self.cost_capped = Some(self.cost_capped.unwrap_or(0) + 1);
        }
        if let Some(retries) = a.retries {
            self.retries = Some(self.retries.unwrap_or(0).saturating_add(retries));
        }
        if let Some(calls) = a.tool_calls {
            self.tool_calls = Some(self.tool_calls.unwrap_or(0).saturating_add(calls));
        }
        if let Some(tokens) = a.tokens {
            self.tokens = Some(self.tokens.unwrap_or(0).saturating_add(tokens));
        }
        // Keep reported incidents and spend visible even on an identity mismatch.
        match a.outcome {
            Outcome::Accepted if slot.matched => self.accepted += 1,
            Outcome::Rejected if slot.matched => self.rejected += 1,
            Outcome::CriticalFailure => self.critical_failures += 1,
            Outcome::Timeout => self.timeouts += 1,
            Outcome::InfrastructureError => self.infrastructure_errors += 1,
            _ => {}
        }
        if let Some(cost) = a.cost_microdollars {
            self.over_budget += usize::from(cost > cap);
            self.known_spend = self
                .known_spend
                .checked_add(cost)
                .filter(|n| *n <= MAX_SAFE_INTEGER)
                .ok_or_else(|| anyhow::anyhow!("unsafe total spend"))?;
        } else {
            self.unpriced += 1;
        }
        Ok(())
    }

    fn finish(&mut self) {
        if self.missing == 0 && self.unpriced == 0 {
            self.total_microdollars = Some(self.known_spend);
        }
        if self.accepted > 0 {
            self.microdollars_per_acceptance = self
                .total_microdollars
                .map(|total| total as f64 / self.accepted as f64);
        }
    }
}

#[derive(Default, Serialize)]
struct Pairs {
    baseline_wins: usize,
    challenger_wins: usize,
    both_accepted: usize,
    both_rejected: usize,
    inconclusive: usize,
}

#[derive(Serialize)]
struct Timing {
    samples: usize,
    baseline_median_ms: Option<f64>,
    challenger_median_ms: Option<f64>,
}

fn median(mut values: Vec<u32>) -> Option<f64> {
    values.sort_unstable();
    let n = values.len();
    if n == 0 {
        return None;
    }
    Some((f64::from(values[(n - 1) / 2]) + f64::from(values[n / 2])) / 2.0)
}

fn timing(values: Vec<(u32, u32)>) -> Timing {
    let samples = values.len();
    let (left, right) = values.into_iter().unzip();
    Timing {
        samples,
        baseline_median_ms: median(left),
        challenger_median_ms: median(right),
    }
}

#[derive(Serialize)]
struct Summary {
    baseline: Arm,
    challenger: Arm,
    pairs: Pairs,
    first_useful: Timing,
    completion: Timing,
}

type Pair<'a> = (Slot<'a>, Slot<'a>);

fn summarize(rows: &[Pair<'_>], cap: u64) -> Result<Summary> {
    let (mut baseline, mut challenger) = (Arm::default(), Arm::default());
    let mut pairs = Pairs::default();
    let (mut useful, mut completion) = (Vec::new(), Vec::new());
    for &(a, b) in rows {
        baseline.record(a, cap)?;
        challenger.record(b, cap)?;
        match (a.grade(), b.grade()) {
            (Some(true), Some(false)) => pairs.baseline_wins += 1,
            (Some(false), Some(true)) => pairs.challenger_wins += 1,
            (Some(false), Some(false)) => pairs.both_rejected += 1,
            (Some(true), Some(true)) => {
                pairs.both_accepted += 1;
                if let (Some(x), Some(y)) = (a.record, b.record) {
                    completion.push((x.elapsed_ms, y.elapsed_ms));
                    if let Some(times) = x.first_useful_ms.zip(y.first_useful_ms) {
                        useful.push(times);
                    }
                }
            }
            _ => pairs.inconclusive += 1,
        }
    }
    baseline.finish();
    challenger.finish();
    Ok(Summary {
        baseline,
        challenger,
        pairs,
        first_useful: timing(useful),
        completion: timing(completion),
    })
}

#[derive(Serialize)]
pub(super) struct Report<'a> {
    version: u8,
    evidence: &'static str,
    execution_authorized: bool,
    comparison: &'static str,
    plan_sha256: &'a str,
    baseline: &'a Configuration,
    challenger: &'a Configuration,
    cases: BTreeMap<&'a str, Summary>,
    regressions: Vec<&'a str>,
    total: Summary,
}

pub(super) fn compare<'a>(plan: &'a Plan, text: &str) -> Result<Report<'a>> {
    reject_secrets(text)?;
    let data: Results = serde_json::from_str(text)
        .map_err(|_| anyhow::anyhow!("invalid benchmark results schema"))?;
    ensure!(
        data.version == 1 && data.plan_sha256 == plan.plan_sha256,
        "results do not match plan"
    );
    let suite = &plan.suite;
    let n = usize::from(suite.pairs) * suite.cases.len();
    ensure!(data.attempts.len() <= 2 * n, "too many attempts");
    let mut attempts = BTreeMap::new();
    for a in &data.attempts {
        ensure!(
            a.first_useful_ms.is_none_or(|ms| ms <= a.elapsed_ms),
            "invalid response time"
        );
        ensure!(
            a.observed_case_sha256.as_deref().is_none_or(digest)
                && a.observed_config_sha256.as_deref().is_none_or(digest),
            "invalid observed digest"
        );
        ensure!(
            attempts
                .insert((a.case.as_str(), a.pair, a.side), a)
                .is_none(),
            "duplicate attempt"
        );
    }
    let mut rows = Vec::with_capacity(n);
    let mut cases = BTreeMap::new();
    let mut regressions = Vec::new();
    let cap = suite.max_microdollars_per_attempt;
    for case in &suite.cases {
        let id = case.id.as_str();
        let start = rows.len();
        for pair in 1..=suite.pairs {
            let mut slot = |side, config: &str| {
                Slot::new(attempts.remove(&(id, pair, side)), &case.sha256, config)
            };
            rows.push((
                slot(Side::Baseline, &plan.baseline_sha256),
                slot(Side::Challenger, &plan.challenger_sha256),
            ));
        }
        let result = summarize(&rows[start..], cap)?;
        if result.challenger.accepted < result.baseline.accepted {
            regressions.push(id);
        }
        cases.insert(id, result);
    }
    ensure!(attempts.is_empty(), "unplanned attempt");
    Ok(Report {
        version: 1,
        evidence: suite.evidence(),
        execution_authorized: false,
        comparison: suite.comparison(),
        plan_sha256: &plan.plan_sha256,
        baseline: &suite.baseline,
        challenger: &suite.challenger,
        cases,
        regressions,
        total: summarize(&rows, cap)?,
    })
}

fn number(n: Option<f64>) -> String {
    n.map_or_else(|| "unknown".into(), |v| format!("{v:.1}"))
}

fn dollars(arm: &Arm) -> String {
    arm.microdollars_per_acceptance
        .map_or_else(|| "unknown".into(), |value| format!("${:.6}", value / 1e6))
}

impl Report<'_> {
    pub(super) fn verified_counts(&self, case: &str) -> Result<([usize; 2], [usize; 2])> {
        let row = self
            .cases
            .get(case)
            .ok_or_else(|| anyhow::anyhow!("unknown case"))?;
        ensure!(
            self.total.baseline.unverified == 0 && self.total.challenger.unverified == 0,
            "unverified benchmark pins"
        );
        ensure!(
            row.pairs.inconclusive == 0 && row.baseline.planned == row.challenger.planned,
            "incomplete comparison"
        );
        Ok((
            [row.baseline.accepted, row.baseline.planned],
            [row.challenger.accepted, row.challenger.planned],
        ))
    }

    pub(super) fn print(&self, out: &mut impl Write) -> Result<()> {
        writeln!(out, "\nAccepted attempts           Baseline   Challenger")?;
        for (name, s) in self
            .cases
            .iter()
            .map(|(&name, s)| (name, s))
            .chain([("Total", &self.total)])
        {
            let (a, b) = (&s.baseline, &s.challenger);
            let flag = if b.accepted < a.accepted {
                "  fewer passes"
            } else {
                ""
            };
            writeln!(
                out,
                "{name:<25} {:>5}/{:<5} {:>5}/{:<5}{flag}",
                a.accepted, a.planned, b.accepted, b.planned
            )?;
            for (side, arm) in [("baseline", a), ("challenger", b)] {
                if arm.critical_failures
                    + arm.timeouts
                    + arm.infrastructure_errors
                    + arm.missing
                    + arm.unverified
                    + arm.over_budget
                    + arm.unpriced
                    > 0
                {
                    writeln!(
                        out,
                        "  {side}: {} critical, {} timeout, {} infrastructure, {} missing, {} unverified, {} over budget, {} unpriced",
                        arm.critical_failures,
                        arm.timeouts,
                        arm.infrastructure_errors,
                        arm.missing,
                        arm.unverified,
                        arm.over_budget,
                        arm.unpriced
                    )?;
                }
            }
        }
        let s = &self.total;
        let p = &s.pairs;
        writeln!(
            out,
            "\nPairs: {} baseline wins, {} challenger wins, {} both passed, {} both failed, {} inconclusive",
            p.baseline_wins, p.challenger_wins, p.both_accepted, p.both_rejected, p.inconclusive
        )?;
        writeln!(
            out,
            "Per accepted result (USD): {} vs {}",
            dollars(&s.baseline),
            dollars(&s.challenger)
        )?;
        for (label, t) in [
            ("First useful reply", &s.first_useful),
            ("Completion", &s.completion),
        ] {
            writeln!(
                out,
                "{label} (median ms, {} matched successes): {} vs {}",
                t.samples,
                number(t.baseline_median_ms),
                number(t.challenger_median_ms)
            )?;
        }
        Ok(())
    }
}
