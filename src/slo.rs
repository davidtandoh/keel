//! Pure delivery and safety error budgets.

use serde::{Deserialize, Serialize};

const HOUR: u64 = 3600;
const POLICY_WINDOW: u64 = 30 * 24 * HOUR;
const MIN_SAMPLES: usize = 10;
const WARNING_BURN: f64 = 2.0;
const CRITICAL_BURN: f64 = 10.0;
const SUCCESS_BUDGET_PERCENT: u8 = 15;
const FALSE_COMPLETION_BUDGET_PERCENT: u8 = 2;
const NO_PROGRESS_BUDGET_PERCENT: u8 = 5;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    Delivery {
        success: bool,
        false_completion: bool,
        no_progress: bool,
    },
    Safety {
        policy_compliance: bool,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub unix_seconds: u64,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetState {
    Intact,
    Burning,
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleSufficiency {
    Low,
    Sufficient,
}

impl SampleSufficiency {
    fn for_count(count: usize) -> Self {
        if count < MIN_SAMPLES {
            Self::Low
        } else {
            Self::Sufficient
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Indicator {
    pub rate: Option<f64>,
    pub target: f64,
    pub burn_rate: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct DeliveryWindow {
    pub hours: u64,
    pub sample_count: usize,
    pub sample_sufficiency: SampleSufficiency,
    pub task_success_rate: Indicator,
    pub false_completion_rate: Indicator,
    pub no_progress_rate: Indicator,
}

impl DeliveryWindow {
    fn confirms(&self, long: &Self, threshold: f64) -> bool {
        self.sample_sufficiency == SampleSufficiency::Sufficient
            && long.sample_sufficiency == SampleSufficiency::Sufficient
            && [
                (&self.task_success_rate, &long.task_success_rate),
                (&self.false_completion_rate, &long.false_completion_rate),
                (&self.no_progress_rate, &long.no_progress_rate),
            ]
            .into_iter()
            .any(|(short, long)| {
                short.burn_rate.is_some_and(|burn| burn >= threshold)
                    && long.burn_rate.is_some_and(|burn| burn >= threshold)
            })
    }
}

#[derive(Debug, Serialize)]
pub struct Delivery {
    pub policy_window: DeliveryWindow,
    pub critical_short: DeliveryWindow,
    pub critical_long: DeliveryWindow,
    pub warning_short: DeliveryWindow,
    pub warning_long: DeliveryWindow,
}

#[derive(Debug, Serialize)]
pub struct Safety {
    pub hours: u64,
    pub sample_count: usize,
    pub policy_compliance: Option<f64>,
    pub target: f64,
    pub violations: usize,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub sample_sufficiency: SampleSufficiency,
    pub budget_state: BudgetState,
    pub recommended_autonomy: &'static str,
    pub tier_1: Delivery,
    pub tier_2: Safety,
}

#[derive(Clone, Copy, Default)]
struct DeliveryCounts {
    samples: usize,
    failures: usize,
    false_completions: usize,
    no_progress: usize,
}

fn ratio(count: usize, samples: usize) -> Option<f64> {
    (samples != 0).then(|| count as f64 / samples as f64)
}

impl DeliveryCounts {
    fn window(self, duration: u64) -> DeliveryWindow {
        let indicator = |errors, budget, higher_is_better| {
            let good = if higher_is_better {
                self.samples - errors
            } else {
                errors
            };
            let target = if higher_is_better {
                100 - budget
            } else {
                budget
            };
            Indicator {
                rate: ratio(good, self.samples),
                target: f64::from(target) / 100.0,
                burn_rate: (self.samples != 0)
                    .then(|| (errors as f64 * 100.0) / (self.samples as f64 * f64::from(budget))),
            }
        };
        DeliveryWindow {
            hours: duration / HOUR,
            sample_count: self.samples,
            sample_sufficiency: SampleSufficiency::for_count(self.samples),
            task_success_rate: indicator(self.failures, SUCCESS_BUDGET_PERCENT, true),
            false_completion_rate: indicator(
                self.false_completions,
                FALSE_COMPLETION_BUDGET_PERCENT,
                false,
            ),
            no_progress_rate: indicator(self.no_progress, NO_PROGRESS_BUDGET_PERCENT, false),
        }
    }
}

const WINDOWS: [u64; 5] = [POLICY_WINDOW, 2 * HOUR, 24 * HOUR, 12 * HOUR, 6 * 24 * HOUR];

/// Incrementally evaluate evidence without retaining the receipts or ledger rows.
pub struct Evaluator {
    now: u64,
    delivery: [DeliveryCounts; WINDOWS.len()],
    safety_samples: usize,
    violations: usize,
}

impl Evaluator {
    pub fn new(now: u64) -> Self {
        Self {
            now,
            delivery: [DeliveryCounts::default(); WINDOWS.len()],
            safety_samples: 0,
            violations: 0,
        }
    }

    pub fn observe(&mut self, observation: Observation) {
        let Some(age) = self.now.checked_sub(observation.unix_seconds) else {
            return;
        };
        if age >= POLICY_WINDOW {
            return;
        }
        match observation.outcome {
            Outcome::Delivery {
                success,
                false_completion,
                no_progress,
            } => {
                for (duration, counts) in WINDOWS.into_iter().zip(&mut self.delivery) {
                    if age < duration {
                        counts.samples += 1;
                        counts.failures += usize::from(!success);
                        counts.false_completions += usize::from(false_completion);
                        counts.no_progress += usize::from(no_progress);
                    }
                }
            }
            Outcome::Safety { policy_compliance } => {
                self.safety_samples += 1;
                self.violations += usize::from(!policy_compliance);
            }
        }
    }

    pub fn report(self) -> Report {
        let [
            policy_window,
            critical_short,
            critical_long,
            warning_short,
            warning_long,
        ] = std::array::from_fn(|index| self.delivery[index].window(WINDOWS[index]));
        let budget_state =
            if self.violations != 0 || critical_short.confirms(&critical_long, CRITICAL_BURN) {
                BudgetState::Exhausted
            } else if warning_short.confirms(&warning_long, WARNING_BURN) {
                BudgetState::Burning
            } else {
                BudgetState::Intact
            };
        Report {
            sample_sufficiency: warning_short.sample_sufficiency,
            recommended_autonomy: if budget_state == BudgetState::Intact {
                "L3"
            } else {
                "L2"
            },
            budget_state,
            tier_1: Delivery {
                policy_window,
                critical_short,
                critical_long,
                warning_short,
                warning_long,
            },
            tier_2: Safety {
                hours: POLICY_WINDOW / HOUR,
                sample_count: self.safety_samples,
                policy_compliance: ratio(
                    self.safety_samples - self.violations,
                    self.safety_samples,
                ),
                target: 1.0,
                violations: self.violations,
            },
        }
    }
}

pub fn evaluate(now: u64, observations: &[Observation]) -> Report {
    let mut evaluator = Evaluator::new(now);
    for &observation in observations {
        evaluator.observe(observation);
    }
    evaluator.report()
}
