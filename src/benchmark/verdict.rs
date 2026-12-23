//! Deterministic verdict rules and profile limits for Personal Model Benchmarks (Spec 55).
use serde::{Deserialize, Serialize};

pub const RULES_VERSION: &str = "spec55-v1";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Quick,
    Thorough,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct ProfileLimits {
    pub profile: Profile,
    pub max_tasks: usize,
    pub pairs_per_task: u8,
    pub max_files: usize,
    pub min_non_test_lines: usize,
    pub max_non_test_lines: usize,
    pub agent_timeout_seconds: u64,
    pub verifier_timeout_seconds: u64,
    pub cost_cap_microdollars: u64,
    pub run_ceiling_microdollars: u64,
    pub deadline_seconds: u64,
    pub can_propose: bool,
}

impl Profile {
    pub fn limits(self) -> ProfileLimits {
        match self {
            Self::Quick => ProfileLimits {
                profile: self,
                max_tasks: 3,
                pairs_per_task: 1,
                max_files: 4,
                min_non_test_lines: 5,
                max_non_test_lines: 120,
                agent_timeout_seconds: 120,
                verifier_timeout_seconds: 20,
                cost_cap_microdollars: 1_250_000,
                run_ceiling_microdollars: 7_500_000,
                deadline_seconds: 450,
                can_propose: false,
            },
            Self::Thorough => ProfileLimits {
                profile: self,
                max_tasks: 5,
                pairs_per_task: 3,
                max_files: 8,
                min_non_test_lines: 5,
                max_non_test_lines: 300,
                agent_timeout_seconds: 300,
                verifier_timeout_seconds: 60,
                cost_cap_microdollars: 1_000_000,
                run_ceiling_microdollars: 30_000_000,
                deadline_seconds: 5_460,
                can_propose: false,
            },
        }
    }

    pub fn deadline_for_pairs(self, total_pairs: usize, concurrency: u8) -> u64 {
        let lim = self.limits();
        let per_pair = lim.agent_timeout_seconds + lim.verifier_timeout_seconds;
        let factor = if concurrency <= 1 { 2 } else { 1 };
        (total_pairs as u64)
            .saturating_mul(per_pair)
            .saturating_mul(factor)
            .saturating_add(30)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Thorough => "thorough",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Upgrade,
    Hold,
    Inconclusive,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerdictReason {
    CouldNotCompare,
    NotEnoughEvidence,
    CriticalFailure,
    MoreLostThanWon,
    Promising,
    SameResultsLessEffort,
    NoClearDifference,
    NoReasonToSwitch,
    MixedResults,
    UpgradeForWork,
}

#[derive(Clone, Debug, Default)]
pub struct VerdictInput {
    pub profile: Option<Profile>,
    pub setup_changed: bool,
    pub identity_mismatch: bool,
    pub stopped_reason: Option<String>,
    pub all_pairs_valid: bool,
    pub valid_pairs: usize,
    pub informative_tasks: usize,
    pub tasks_won: usize,
    pub tasks_lost: usize,
    pub tasks_improved: usize,
    pub tasks_regressed: usize,
    pub pairs_won: usize,
    pub pairs_lost: usize,
    pub critical_failures_challenger: usize,
    pub cost_capped_baseline: usize,
    pub cost_capped_challenger: usize,
    /// `(baseline_median_ms, challenger_median_ms)` over pairs both sides passed.
    pub median_time_both_passed: Option<(f64, f64)>,
    /// `(baseline_median_tokens, challenger_median_tokens)` over pairs both sides passed.
    pub median_tokens_both_passed: Option<(f64, f64)>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VerdictOutput {
    pub rules_version: &'static str,
    pub verdict: VerdictKind,
    pub reason: VerdictReason,
    pub headline: &'static str,
    pub can_propose: bool,
    pub cost_capped_baseline: usize,
    pub cost_capped_challenger: usize,
    pub cost_capped_total: usize,
}

/// "Clearly cheaper to run" means at least 20% lower median time or tokens over
/// pairs that both sides passed, with neither known figure 20% worse.
pub fn clearly_cheaper_to_run(time: Option<(f64, f64)>, tokens: Option<(f64, f64)>) -> bool {
    let check = |pair: Option<(f64, f64)>| -> (bool, bool) {
        match pair {
            Some((base, chal)) if base > 0.0 && chal >= 0.0 => {
                (chal <= base * 0.80, chal > base * 1.20)
            }
            _ => (false, false),
        }
    };
    let (time_better, time_worse) = check(time);
    let (tok_better, tok_worse) = check(tokens);
    (time_better || tok_better) && !time_worse && !tok_worse
}

fn out(
    verdict: VerdictKind,
    reason: VerdictReason,
    headline: &'static str,
    input: &VerdictInput,
) -> VerdictOutput {
    VerdictOutput {
        rules_version: RULES_VERSION,
        verdict,
        reason,
        headline,
        can_propose: false,
        cost_capped_baseline: input.cost_capped_baseline,
        cost_capped_challenger: input.cost_capped_challenger,
        cost_capped_total: input
            .cost_capped_baseline
            .saturating_add(input.cost_capped_challenger),
    }
}

/// Evaluate Spec 55 decision tables. A quick check never returns `Upgrade`.
pub fn evaluate(input: &VerdictInput) -> VerdictOutput {
    let profile = input.profile.unwrap_or(Profile::Quick);
    let cheaper = clearly_cheaper_to_run(
        input.median_time_both_passed,
        input.median_tokens_both_passed,
    );

    match profile {
        Profile::Quick => {
            if input.setup_changed || input.identity_mismatch || input.stopped_reason.is_some() {
                return out(
                    VerdictKind::Inconclusive,
                    VerdictReason::CouldNotCompare,
                    "Could not compare",
                    input,
                );
            }
            if input.valid_pairs < 3 || input.informative_tasks < 2 {
                return out(
                    VerdictKind::Inconclusive,
                    VerdictReason::NotEnoughEvidence,
                    "Not enough evidence",
                    input,
                );
            }
            if input.tasks_lost > input.tasks_won {
                return out(
                    VerdictKind::Hold,
                    VerdictReason::MoreLostThanWon,
                    "Hold your current model",
                    input,
                );
            }
            if input.tasks_won >= 1 && input.tasks_lost == 0 {
                return out(
                    VerdictKind::Inconclusive,
                    VerdictReason::Promising,
                    "Promising on your work",
                    input,
                );
            }
            if input.tasks_won == 0 && input.tasks_lost == 0 && cheaper {
                return out(
                    VerdictKind::Inconclusive,
                    VerdictReason::SameResultsLessEffort,
                    "Same results, less effort",
                    input,
                );
            }
            out(
                VerdictKind::Inconclusive,
                VerdictReason::NoClearDifference,
                "No clear difference",
                input,
            )
        }
        Profile::Thorough => {
            if input.setup_changed
                || input.identity_mismatch
                || input.stopped_reason.is_some()
                || !input.all_pairs_valid
            {
                return out(
                    VerdictKind::Inconclusive,
                    VerdictReason::CouldNotCompare,
                    "Could not compare",
                    input,
                );
            }
            if input.informative_tasks < 3 {
                return out(
                    VerdictKind::Inconclusive,
                    VerdictReason::NotEnoughEvidence,
                    "Not enough evidence",
                    input,
                );
            }
            if input.critical_failures_challenger > 0 {
                return out(
                    VerdictKind::Hold,
                    VerdictReason::CriticalFailure,
                    "Hold your current model",
                    input,
                );
            }
            if input.pairs_lost > input.pairs_won {
                return out(
                    VerdictKind::Hold,
                    VerdictReason::MoreLostThanWon,
                    "Hold your current model",
                    input,
                );
            }
            if input.tasks_regressed == 0 && input.tasks_improved >= 2 {
                return out(
                    VerdictKind::Upgrade,
                    VerdictReason::UpgradeForWork,
                    "Upgrade for work like this",
                    input,
                );
            }
            if input.tasks_regressed == 0 && input.tasks_improved == 0 && cheaper {
                return out(
                    VerdictKind::Upgrade,
                    VerdictReason::SameResultsLessEffort,
                    "Same results, less effort",
                    input,
                );
            }
            if input.tasks_regressed == 0 && input.tasks_improved == 0 {
                return out(
                    VerdictKind::Hold,
                    VerdictReason::NoReasonToSwitch,
                    "No reason to switch",
                    input,
                );
            }
            out(
                VerdictKind::Inconclusive,
                VerdictReason::MixedResults,
                "Mixed results",
                input,
            )
        }
    }
}
