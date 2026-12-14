use serde::Serialize;

use crate::probe::Metrics;
use crate::schema::{GIB, MIB, Resources};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum State {
    Green,
    Yellow,
    Red,
}

#[derive(Debug, Serialize)]
pub struct Governor<'a> {
    pub state: State,
    pub reasons: Vec<String>,
    pub recommended_worker_idle_timeout_s: u32,
    pub allow_background_spawns: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub soft_yellow_eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub housekeeping_nudge: Option<String>,
    pub metrics: &'a Metrics,
}

pub fn evaluate<'a>(metrics: &'a Metrics, policy: &Resources) -> Governor<'a> {
    let mut state = State::Green;
    let mut reasons = Vec::new();
    let mut assess = |condition, message: String| {
        state = state.max(condition);
        reasons.push(message);
    };
    let ram_healthy = match metrics.ram_used_bytes.zip(metrics.ram_total_bytes) {
        Some((used, total)) if total > 0 && used <= total => {
            let percent = u128::from(used) * 100;
            if percent >= u128::from(total) * u128::from(policy.red_ram_used_percent) {
                assess(
                    State::Red,
                    format!("RAM usage is at or above {}%", policy.red_ram_used_percent),
                );
                false
            } else if percent >= u128::from(total) * u128::from(policy.max_ram_used_percent) {
                assess(
                    State::Yellow,
                    format!("RAM usage is at or above {}%", policy.max_ram_used_percent),
                );
                false
            } else {
                true
            }
        }
        _ => {
            assess(State::Red, "RAM measurements unavailable".into());
            false
        }
    };
    let disk_healthy = match metrics.free_disk_bytes {
        Some(bytes) if bytes < policy.critical_disk_bytes() => {
            assess(
                State::Red,
                format!(
                    "free disk is below {:.2} GiB",
                    policy.critical_disk_bytes() as f64 / GIB as f64
                ),
            );
            false
        }
        Some(bytes) if bytes < u64::from(policy.min_free_disk_gb) * GIB => {
            assess(
                State::Yellow,
                format!("free disk is below {} GiB", policy.min_free_disk_gb),
            );
            false
        }
        None => {
            assess(State::Red, "free disk measurement unavailable".into());
            false
        }
        _ => true,
    };
    let attribution_active = metrics
        .swap_attribution
        .as_ref()
        .is_some_and(|attribution| attribution.cause == "active_pressure");
    let explicit_no_pressure =
        !attribution_active && metrics.active_memory_pressure == Some(false) && ram_healthy;
    match metrics.swap_used_bytes {
        Some(bytes) if ram_healthy && disk_healthy && explicit_no_pressure => {
            if bytes > policy.cold_swap_ceiling_bytes() {
                assess(
                    State::Red,
                    format!(
                        "cold swap exceeds {} MiB ceiling",
                        policy.cold_swap_ceiling_bytes() / MIB
                    ),
                );
            } else if bytes > u64::from(policy.max_swap_mb) * MIB {
                assess(
                    State::Yellow,
                    format!(
                        "cold swap exceeds {} MiB (no active pressure)",
                        policy.max_swap_mb
                    ),
                );
            }
        }
        Some(bytes) if bytes > policy.critical_swap_bytes() => {
            assess(
                State::Red,
                format!("swap exceeds {} MiB", policy.critical_swap_bytes() / MIB),
            );
        }
        Some(bytes) if bytes > u64::from(policy.max_swap_mb) * MIB => {
            assess(
                State::Yellow,
                format!("swap exceeds {} MiB", policy.max_swap_mb),
            );
        }
        None => {
            assess(State::Red, "swap measurement unavailable".into());
        }
        Some(_) => {}
    }
    let soft_yellow_eligible =
        state == State::Yellow && ram_healthy && disk_healthy && explicit_no_pressure;
    let yellow_cap = u32::from(
        policy
            .yellow_max_background_workers
            .min(policy.max_concurrent_workers),
    );
    let allow_background_spawns = match state {
        State::Green => true,
        State::Yellow => {
            soft_yellow_eligible
                && yellow_cap > 0
                && metrics
                    .active_workers
                    .is_some_and(|active| active < yellow_cap)
        }
        State::Red => false,
    };
    let housekeeping_nudge = (state == State::Yellow && allow_background_spawns).then(|| {
        "host is running under throttled Yellow capacity; run `keel housekeep --dry-run --json`"
            .to_owned()
    });
    let idle = policy.worker_idle_timeout_s;
    Governor {
        state,
        reasons,
        recommended_worker_idle_timeout_s: match state {
            State::Green => idle,
            State::Yellow | State::Red => idle.min(600),
        },
        allow_background_spawns,
        soft_yellow_eligible,
        housekeeping_nudge,
        metrics,
    }
}

pub fn storage_pressure(
    metrics: &Metrics,
    policy: &Resources,
) -> impl Iterator<Item = (State, String)> {
    let swap = match metrics.swap_used_bytes {
        Some(bytes) if bytes > policy.critical_swap_bytes() => Some((
            State::Red,
            format!("swap exceeds {} MiB", policy.critical_swap_bytes() / MIB),
        )),
        Some(bytes) if bytes > u64::from(policy.max_swap_mb) * MIB => Some((
            State::Yellow,
            format!("swap exceeds {} MiB", policy.max_swap_mb),
        )),
        None => Some((State::Red, "swap measurement unavailable".into())),
        _ => None,
    };
    let disk = match metrics.free_disk_bytes {
        Some(bytes) if bytes < policy.critical_disk_bytes() => Some((
            State::Red,
            format!(
                "free disk is below {:.2} GiB",
                policy.critical_disk_bytes() as f64 / GIB as f64
            ),
        )),
        Some(bytes) if bytes < u64::from(policy.min_free_disk_gb) * GIB => Some((
            State::Yellow,
            format!("free disk is below {} GiB", policy.min_free_disk_gb),
        )),
        None => Some((State::Red, "free disk measurement unavailable".into())),
        _ => None,
    };
    [swap, disk].into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> Metrics {
        Metrics {
            ram_total_bytes: Some(16 * GIB),
            ram_used_bytes: Some(8 * GIB),
            swap_used_bytes: Some(GIB),
            free_disk_bytes: Some(20 * GIB),
            ..Metrics::default()
        }
    }

    #[test]
    fn green_at_healthy_boundaries() {
        let metrics = metrics();
        let report = evaluate(&metrics, &Resources::default());
        assert_eq!(report.state, State::Green);
        assert!(report.reasons.is_empty());
        assert_eq!(report.recommended_worker_idle_timeout_s, 1800);
        assert!(report.allow_background_spawns);
    }

    #[test]
    fn configured_swap_limits_are_inclusive_to_the_byte() {
        let policy = Resources {
            max_swap_mb: 200,
            red_swap_mb: Some(500),
            ..Resources::default()
        };
        let mut sample = metrics();
        for (swap, expected) in [
            (200 * MIB, State::Green),
            (200 * MIB + 1, State::Yellow),
            (500 * MIB, State::Yellow),
            (500 * MIB + 1, State::Red),
        ] {
            sample.swap_used_bytes = Some(swap);
            let verdict = evaluate(&sample, &policy);
            assert_eq!(verdict.state, expected, "{swap} bytes");
            assert_eq!(verdict.allow_background_spawns, expected == State::Green);
        }
    }

    #[test]
    fn yellow_uses_configured_thresholds_and_never_extends_idle_timeout() {
        let metrics = metrics();
        let resources = Resources {
            max_swap_mb: 512,
            worker_idle_timeout_s: 300,
            ..Resources::default()
        };
        let report = evaluate(&metrics, &resources);
        assert_eq!(report.state, State::Yellow);
        assert_eq!(report.recommended_worker_idle_timeout_s, 300);
        assert!(!report.allow_background_spawns);
    }

    #[test]
    fn red_for_critical_pressure_or_missing_metrics() {
        let mut metrics = metrics();
        metrics.free_disk_bytes = Some(10 * GIB - 1);
        metrics.ram_used_bytes = Some(16 * GIB);
        let report = evaluate(&metrics, &Resources::default());
        assert_eq!(report.state, State::Red);
        assert_eq!(report.reasons.len(), 2);
        assert!(!report.allow_background_spawns);
        metrics.swap_used_bytes = None;
        assert_eq!(evaluate(&metrics, &Resources::default()).reasons.len(), 3);
    }

    #[test]
    fn spec_20_cold_swap_calibration_and_opt_in_yellow_admission() {
        let mut metrics = metrics();
        metrics.swap_used_bytes = Some(2048 * MIB);
        metrics.active_memory_pressure = Some(false);
        metrics.active_workers = Some(0);

        // Baseline default (yellow_max_background_workers = 0) stays blocked.
        let baseline = evaluate(&metrics, &Resources::default());
        assert_eq!(baseline.state, State::Yellow);
        assert!(baseline.soft_yellow_eligible);
        assert!(!baseline.allow_background_spawns);
        assert!(baseline.housekeeping_nudge.is_none());
        assert_eq!(baseline.recommended_worker_idle_timeout_s, 600);
        assert!(
            baseline
                .reasons
                .iter()
                .any(|reason| reason.contains("cold swap exceeds"))
        );

        // Opt-in throttled Yellow admission admits within cap and emits nudge.
        let policy = Resources {
            yellow_max_background_workers: 1,
            cold_swap_ceiling_mb: Some(4096),
            ..Resources::default()
        };
        let admitted = evaluate(&metrics, &policy);
        assert_eq!(admitted.state, State::Yellow);
        assert!(admitted.soft_yellow_eligible);
        assert!(admitted.allow_background_spawns);
        assert_eq!(admitted.recommended_worker_idle_timeout_s, 600);
        assert!(admitted.housekeeping_nudge.is_some());

        // Reaching cap or missing worker count fails closed.
        metrics.active_workers = Some(1);
        assert!(!evaluate(&metrics, &policy).allow_background_spawns);
        metrics.active_workers = None;
        assert!(!evaluate(&metrics, &policy).allow_background_spawns);

        // Unknown or active memory pressure fails closed even with worker headroom.
        metrics.active_workers = Some(0);
        metrics.active_memory_pressure = None;
        let unknown_pressure = evaluate(&metrics, &policy);
        assert!(!unknown_pressure.soft_yellow_eligible);
        assert!(!unknown_pressure.allow_background_spawns);

        metrics.active_memory_pressure = Some(true);
        let active_pressure = evaluate(&metrics, &policy);
        assert!(!active_pressure.soft_yellow_eligible);
        assert!(!active_pressure.allow_background_spawns);

        // Exceeding cold swap ceiling triggers Red regardless of pressure.
        metrics.active_memory_pressure = Some(false);
        metrics.swap_used_bytes = Some(4096 * MIB + 1);
        let red = evaluate(&metrics, &policy);
        assert_eq!(red.state, State::Red);
        assert!(!red.allow_background_spawns);
    }
}
