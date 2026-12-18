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

impl std::fmt::Display for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            State::Green => "GREEN",
            State::Yellow => "YELLOW",
            State::Red => "RED",
        })
    }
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
    let active_pressure = attribution_active || metrics.active_memory_pressure == Some(true);
    let explicit_no_pressure =
        !active_pressure && metrics.active_memory_pressure == Some(false) && ram_healthy;
    let swap_partition_pressured = match (metrics.swap_used_bytes, metrics.swap_total_bytes) {
        (Some(used), Some(total)) if total > 0 && used <= total => {
            let percent = u128::from(used) * 100;
            if percent >= u128::from(total) * 95 {
                assess(State::Red, "swap partition is at or above 95%".into());
                true
            } else if percent >= u128::from(total) * 85 {
                assess(State::Yellow, "swap partition is at or above 85%".into());
                true
            } else {
                false
            }
        }
        _ => false,
    };
    match metrics.swap_used_bytes {
        None => {
            assess(State::Red, "swap measurement unavailable".into());
        }
        Some(bytes) if active_pressure => {
            let critical_psi = metrics
                .swap_attribution
                .as_ref()
                .and_then(|attr| attr.psi_some_avg10)
                .is_some_and(|psi| psi >= 25.0);
            let critical_free = metrics
                .swap_attribution
                .as_ref()
                .and_then(|attr| attr.memory_free_percent)
                .is_some_and(|free| free <= 5);
            if bytes > policy.critical_swap_bytes() || critical_psi || critical_free {
                assess(
                    State::Red,
                    format!(
                        "active OS memory pressure ({:.0} MiB swap)",
                        bytes as f64 / MIB as f64
                    ),
                );
            } else {
                assess(State::Yellow, "active OS memory pressure".into());
            }
        }
        Some(bytes) if explicit_no_pressure && disk_healthy => {
            if let Some(ceiling_mb) = policy.cold_swap_ceiling_mb
                && bytes > u64::from(ceiling_mb) * MIB
            {
                assess(
                    State::Red,
                    format!("cold swap exceeds configured {ceiling_mb} MiB ceiling"),
                );
            }
        }
        Some(bytes) if !swap_partition_pressured => {
            if bytes > policy.critical_swap_bytes() {
                assess(
                    State::Red,
                    format!("swap exceeds {} MiB", policy.critical_swap_bytes() / MIB),
                );
            } else if bytes > u64::from(policy.max_swap_mb) * MIB {
                assess(
                    State::Yellow,
                    format!("swap exceeds {} MiB", policy.max_swap_mb),
                );
            }
        }
        Some(_) => {}
    }
    let soft_yellow_eligible = state == State::Yellow
        && ram_healthy
        && disk_healthy
        && explicit_no_pressure
        && !swap_partition_pressured;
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
    let attribution_active = metrics
        .swap_attribution
        .as_ref()
        .is_some_and(|attribution| attribution.cause == "active_pressure");
    let active_pressure = attribution_active || metrics.active_memory_pressure == Some(true);
    let partition_pressure = match (metrics.swap_used_bytes, metrics.swap_total_bytes) {
        (Some(used), Some(total)) if total > 0 && used <= total => {
            let percent = u128::from(used) * 100;
            if percent >= u128::from(total) * 95 {
                Some((State::Red, "swap partition is at or above 95%".into()))
            } else if percent >= u128::from(total) * 85 {
                Some((State::Yellow, "swap partition is at or above 85%".into()))
            } else {
                None
            }
        }
        _ => None,
    };
    let swap = match metrics.swap_used_bytes {
        None => Some((State::Red, "swap measurement unavailable".into())),
        Some(_) if partition_pressure.is_some() => partition_pressure,
        Some(bytes) if !active_pressure && metrics.active_memory_pressure == Some(false) => policy
            .cold_swap_ceiling_mb
            .filter(|&ceiling_mb| bytes > u64::from(ceiling_mb) * MIB)
            .map(|ceiling_mb| {
                (
                    State::Red,
                    format!("cold swap exceeds configured {ceiling_mb} MiB ceiling"),
                )
            }),
        Some(bytes) if active_pressure => Some((
            if bytes > policy.critical_swap_bytes() {
                State::Red
            } else {
                State::Yellow
            },
            "active OS memory pressure".into(),
        )),
        Some(bytes) if bytes > policy.critical_swap_bytes() => Some((
            State::Red,
            format!("swap exceeds {} MiB", policy.critical_swap_bytes() / MIB),
        )),
        Some(bytes) if bytes > u64::from(policy.max_swap_mb) * MIB => Some((
            State::Yellow,
            format!("swap exceeds {} MiB", policy.max_swap_mb),
        )),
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
    fn cold_swap_without_active_pressure_stays_green_unless_explicitly_capped() {
        let mut metrics = metrics();
        metrics.swap_used_bytes = Some(6650 * MIB);
        metrics.active_memory_pressure = Some(false);
        metrics.active_workers = Some(0);

        // Default cold_swap_ceiling_mb: None keeps healthy cold swap Green telemetry only.
        let report = evaluate(&metrics, &Resources::default());
        assert_eq!(report.state, State::Green);
        assert!(report.reasons.is_empty());
        assert!(report.allow_background_spawns);
        assert!(
            storage_pressure(&metrics, &Resources::default())
                .next()
                .is_none()
        );

        // Explicit opt-in cold_swap_ceiling_mb still caps cold swap at Red when exceeded.
        let policy = Resources {
            cold_swap_ceiling_mb: Some(4096),
            ..Resources::default()
        };
        metrics.swap_used_bytes = Some(4096 * MIB);
        assert_eq!(evaluate(&metrics, &policy).state, State::Green);
        metrics.swap_used_bytes = Some(4096 * MIB + 1);
        let red = evaluate(&metrics, &policy);
        assert_eq!(red.state, State::Red);
        assert!(!red.allow_background_spawns);
        assert!(
            red.reasons
                .iter()
                .any(|reason| reason.contains("cold swap exceeds configured 4096 MiB ceiling"))
        );

        // Active OS memory pressure gates admission regardless of cold swap ceiling.
        metrics.swap_used_bytes = Some(512 * MIB);
        metrics.active_memory_pressure = Some(true);
        let active_yellow = evaluate(&metrics, &Resources::default());
        assert_eq!(active_yellow.state, State::Yellow);
        assert!(!active_yellow.soft_yellow_eligible);
        assert!(!active_yellow.allow_background_spawns);

        metrics.swap_used_bytes = Some(4096 * MIB);
        let active_red = evaluate(&metrics, &Resources::default());
        assert_eq!(active_red.state, State::Red);
        assert!(!active_red.allow_background_spawns);

        // Linux swap partition exhaustion (85% Yellow / 95% Red) gates even with active pressure false.
        metrics.active_memory_pressure = Some(false);
        metrics.swap_total_bytes = Some(10 * GIB);
        metrics.swap_used_bytes = Some(85 * GIB / 10);
        assert_eq!(
            evaluate(&metrics, &Resources::default()).state,
            State::Yellow
        );
        metrics.swap_used_bytes = Some(95 * GIB / 10);
        assert_eq!(evaluate(&metrics, &Resources::default()).state, State::Red);

        // Unknown pressure keeps conservative max_swap_mb / red_swap_mb fallback.
        metrics.swap_total_bytes = None;
        metrics.active_memory_pressure = None;
        metrics.swap_used_bytes = Some(2048 * MIB);
        assert_eq!(
            evaluate(&metrics, &Resources::default()).state,
            State::Yellow
        );
        assert!(!evaluate(&metrics, &Resources::default()).allow_background_spawns);
    }
}
