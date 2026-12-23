use serde::{Deserialize, Serialize};

use crate::probe::Metrics;
use crate::schema::{GIB, MIB, Resources};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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
    pub stopped: bool,
    pub resource_admission: Option<ResourceAdmission>,
    pub state: State,
    pub reasons: Vec<String>,
    pub recommended_worker_idle_timeout_s: u32,
    pub allow_background_spawns: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub idle_swap_candidate: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub soft_yellow_eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub housekeeping_nudge: Option<String>,
    /// Separate Spec 52 advisory; never participates in resource admission.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_loop_advisory: Option<keel::patch_loop::PatchLoopAdvisory>,
    pub metrics: &'a Metrics,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceAdmission {
    state: State,
    reasons: Vec<String>,
    recommended_worker_idle_timeout_s: u32,
    allow_background_spawns: bool,
    soft_yellow_eligible: bool,
    housekeeping_nudge: Option<String>,
}

/// Overlay operator control without discarding resource-pressure evidence.
pub fn effective_admission<'a>(
    control: &crate::control::ControlState,
    mut governor: Governor<'a>,
) -> Governor<'a> {
    governor.resource_admission = Some(ResourceAdmission {
        state: governor.state,
        reasons: governor.reasons.clone(),
        recommended_worker_idle_timeout_s: governor.recommended_worker_idle_timeout_s,
        allow_background_spawns: governor.allow_background_spawns,
        soft_yellow_eligible: governor.soft_yellow_eligible,
        housekeeping_nudge: governor.housekeeping_nudge.clone(),
    });
    governor.stopped = control.blocks_new_dispatch();
    if control.blocks_new_dispatch() {
        governor.state = State::Red;
        governor.allow_background_spawns = false;
        governor.soft_yellow_eligible = false;
        governor.housekeeping_nudge = None;
        governor.reasons.insert(
            0,
            format!(
                "emergency stop: {}",
                control
                    .reason
                    .as_deref()
                    .unwrap_or("new dispatch is blocked")
            ),
        );
    }
    governor
}

/// Reuse the cached resource verdict without probing or interpreting display text.
pub fn refresh_serialized_admission(
    value: &mut serde_json::Value,
    control: &crate::control::ControlState,
) {
    let Ok(resource) =
        serde_json::from_value::<ResourceAdmission>(value["resource_admission"].clone())
    else {
        return;
    };
    let metrics = Metrics::default();
    let report = effective_admission(
        control,
        Governor {
            state: resource.state,
            reasons: resource.reasons,
            recommended_worker_idle_timeout_s: resource.recommended_worker_idle_timeout_s,
            allow_background_spawns: resource.allow_background_spawns,
            idle_swap_candidate: false,
            soft_yellow_eligible: resource.soft_yellow_eligible,
            housekeeping_nudge: resource.housekeeping_nudge,
            patch_loop_advisory: None,
            stopped: false,
            resource_admission: None,
            metrics: &metrics,
        },
    );
    value["state"] = serde_json::json!(report.state);
    value["reasons"] = serde_json::json!(report.reasons);
    value["stopped"] = serde_json::json!(report.stopped);
    value["allow_background_spawns"] = serde_json::json!(report.allow_background_spawns);
    value["soft_yellow_eligible"] = serde_json::json!(report.soft_yellow_eligible);
    value["housekeeping_nudge"] = serde_json::json!(report.housekeeping_nudge);
}

const MIN_IDLE_SWAP_RAM_HEADROOM: u64 = 4 * GIB;

/// Read-only evidence that nearly full swap is idle. Admission never consults it;
/// the snapshot is not a reservation or a limit on the child.
fn idle_high_swap_candidate(metrics: &Metrics, policy: &Resources) -> bool {
    metrics.active_memory_pressure == Some(false)
        && metrics.swap_io_quiet == Some(true)
        && metrics.active_workers == Some(0)
        && metrics
            .swap_attribution
            .as_ref()
            .and_then(|entry| entry.psi_some_avg10)
            == Some(0.0)
        && metrics
            .ram_used_bytes
            .zip(metrics.ram_total_bytes)
            .is_some_and(|(used, total)| {
                total.saturating_sub(used) >= MIN_IDLE_SWAP_RAM_HEADROOM
                    && u128::from(used) * 100
                        < u128::from(total) * u128::from(policy.max_ram_used_percent)
            })
        && metrics.free_disk_bytes.is_some_and(|free| {
            free >= u64::from(policy.min_free_disk_gb) * GIB && free >= policy.critical_disk_bytes()
        })
        && metrics
            .swap_used_bytes
            .zip(metrics.swap_total_bytes)
            .is_some_and(|(used, total)| {
                total > 0
                    && used <= total
                    && u128::from(used) * 100 >= u128::from(total) * 85
                    && policy
                        .cold_swap_ceiling_mb
                        .is_none_or(|mb| used <= u64::from(mb) * MIB)
            })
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
    let explicit_no_pressure = metrics.active_memory_pressure == Some(false);
    if let Some((level, reason)) = memory_pressure(metrics) {
        assess(level, reason);
    }
    let soft_yellow_eligible =
        state == State::Yellow && ram_healthy && disk_healthy && explicit_no_pressure;
    let allow_background_spawns = match state {
        State::Green => true,
        State::Yellow => soft_yellow_eligible && has_yellow_slot(metrics.active_workers, policy),
        State::Red => false,
    };
    let housekeeping_nudge = (state == State::Yellow && allow_background_spawns).then(|| {
        "host is running under throttled Yellow capacity; run `keel housekeep --dry-run --json`"
            .to_owned()
    });
    let idle = policy.worker_idle_timeout_s;
    Governor {
        stopped: false,
        resource_admission: None,
        state,
        reasons,
        recommended_worker_idle_timeout_s: match state {
            State::Green => idle,
            State::Yellow | State::Red => idle.min(600),
        },
        allow_background_spawns,
        idle_swap_candidate: idle_high_swap_candidate(metrics, policy),
        soft_yellow_eligible,
        housekeeping_nudge,
        patch_loop_advisory: None,
        metrics,
    }
}

/// An unknown worker count or a zero cap leaves no slot.
fn has_yellow_slot(active_workers: Option<u32>, policy: &Resources) -> bool {
    let cap = policy
        .yellow_max_background_workers
        .min(policy.max_concurrent_workers);
    active_workers.is_some_and(|active| active < u32::from(cap))
}

// PSI and Darwin memory pressure are native OS observations. They happen
// to be carried alongside swap diagnostics, but no swap field/classifier
// participates in admission.
fn memory_pressure(metrics: &Metrics) -> Option<(State, String)> {
    match metrics.active_memory_pressure {
        Some(false) => None,
        Some(true) => {
            let critical = metrics.swap_attribution.as_ref().is_some_and(|sample| {
                sample.psi_some_avg10.is_some_and(|psi| psi >= 25.0)
                    || sample.memory_free_percent.is_some_and(|pct| pct <= 5)
            });
            Some((
                if critical { State::Red } else { State::Yellow },
                "active OS memory pressure".into(),
            ))
        }
        None => Some((State::Yellow, "OS memory pressure unavailable".into())),
    }
}

pub fn storage_pressure(
    metrics: &Metrics,
    policy: &Resources,
) -> impl Iterator<Item = (State, String)> {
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
    let mut memory = memory_pressure(metrics);
    if let Some((_, reason)) = &mut memory
        && let Some(attr) = &metrics.swap_attribution
        && attr.cause == "active_pressure"
        && !attr.summary.is_empty()
    {
        reason.clone_from(&attr.summary);
    }
    [memory, disk].into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_admission_observes_external_stop_and_resume() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("keel-admission-{}", crate::jobs::new_id()?));
        std::fs::create_dir(&dir)?;
        let dir = dir.canonicalize()?;
        let source = dir.join("next.json");
        let destination = dir.join("control.json");
        let sample = metrics();
        for blocked in [false, true, false] {
            std::fs::write(
                &source,
                serde_json::to_vec(&crate::control::ControlState {
                    block_new: blocked,
                    reason: blocked.then(|| "maintenance".to_owned()),
                    ..Default::default()
                })?,
            )?;
            assert!(
                std::process::Command::new("mv")
                    .arg(&source)
                    .arg(&destination)
                    .status()?
                    .success()
            );
            let control = crate::control::read(&dir)?;
            let report = effective_admission(&control, evaluate(&sample, &Resources::default()));
            assert_eq!(
                report.state,
                if blocked { State::Red } else { State::Green }
            );
            assert_eq!(report.allow_background_spawns, !blocked);
            assert_eq!(
                report
                    .reasons
                    .iter()
                    .any(|reason| reason.contains("maintenance")),
                blocked
            );
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn effective_admission_preserves_pressure_evidence() {
        let mut sample = metrics();
        sample.active_memory_pressure = Some(true);
        let control = crate::control::ControlState {
            paused: true,
            reason: Some("maintenance".into()),
            ..Default::default()
        };
        let report = effective_admission(&control, evaluate(&sample, &Resources::default()));
        assert_eq!(report.state, State::Red);
        assert!(report.stopped);
        assert_eq!(report.reasons[0], "emergency stop: maintenance");
        assert!(!report.allow_background_spawns);
        assert!(!report.soft_yellow_eligible);
        assert!(
            report
                .reasons
                .iter()
                .any(|reason| reason.contains("memory pressure"))
        );
        assert!(
            report
                .reasons
                .iter()
                .any(|reason| reason.contains("maintenance"))
        );
    }

    fn metrics() -> Metrics {
        Metrics {
            ram_total_bytes: Some(16 * GIB),
            ram_used_bytes: Some(8 * GIB),
            active_memory_pressure: Some(false),
            swap_used_bytes: Some(GIB),
            free_disk_bytes: Some(20 * GIB),
            ..Metrics::default()
        }
    }

    #[test]
    fn yellow_cap_counts_every_registered_harness() -> anyhow::Result<()> {
        let policy = Resources {
            max_concurrent_workers: 4,
            yellow_max_background_workers: 2,
            ..Resources::default()
        };
        for (listing, allowed) in [
            ("1 sh\n2 omnigent\n", true),
            ("1 agy\n2 sh\n", true),
            ("1 agy\n2 kiro-cli\n", false),
            ("1 antigravity\n2 kiro-cli-chat\n", false),
        ] {
            let active = crate::probe::tests::count_workers(listing, "", "0")?;
            assert_eq!(has_yellow_slot(active, &policy), allowed, "{listing}");
        }
        assert!(!has_yellow_slot(None, &policy));
        assert!(!has_yellow_slot(
            Some(0),
            &Resources {
                yellow_max_background_workers: 0,
                ..policy
            }
        ));
        Ok(())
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
    fn swap_is_diagnostic_only() {
        let policy = Resources {
            max_swap_mb: 1,
            red_swap_mb: Some(2),
            cold_swap_ceiling_mb: Some(3),
            ..Resources::default()
        };
        for total in [None, Some(100 * GIB)] {
            for used in [Some(0), Some(98 * GIB), None] {
                let mut sample = metrics();
                sample.swap_total_bytes = total;
                sample.swap_used_bytes = used;
                let healthy = evaluate(&sample, &policy);
                assert_eq!(healthy.state, State::Green);
                assert!(healthy.allow_background_spawns);
                assert_eq!(healthy.metrics.swap_used_bytes, used);
                assert!(storage_pressure(&sample, &policy).next().is_none());
                for pressure in [Some(true), None] {
                    sample.active_memory_pressure = pressure;
                    let held = evaluate(&sample, &policy);
                    assert_eq!(held.state, State::Yellow);
                    assert!(!held.allow_background_spawns);
                }
            }
        }
    }

    #[test]
    fn yellow_uses_configured_thresholds_and_never_extends_idle_timeout() {
        let mut metrics = metrics();
        metrics.active_memory_pressure = Some(true);
        let resources = Resources {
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
        assert_eq!(evaluate(&metrics, &Resources::default()).reasons.len(), 2);
    }

    fn quiet_linux_swap() -> Metrics {
        let mut sample = metrics();
        sample.swap_total_bytes = Some(8 * GIB);
        sample.swap_used_bytes = Some(8 * GIB - 128 * MIB);
        sample.active_memory_pressure = Some(false);
        sample.swap_io_quiet = Some(true);
        sample.active_workers = Some(0);
        sample.swap_attribution = Some(crate::probe::SwapAttribution {
            cause: "cold_process_swap",
            summary: String::new(),
            psi_some_avg10: Some(0.0),
            memory_free_percent: None,
            shmem_bytes: None,
            tmpfs_tmp_bytes: None,
            process_swap_bytes: None,
            compressor_stored_bytes: None,
            top_processes: Vec::new(),
        });
        sample
    }

    #[test]
    fn idle_high_swap_is_reported_without_changing_admission() {
        let sample = quiet_linux_swap();
        let policy = Resources::default();
        let report = evaluate(&sample, &policy);
        assert_eq!(report.state, State::Green);
        assert!(report.reasons.is_empty());
        assert!(report.allow_background_spawns);
        assert!(report.idle_swap_candidate);

        let changes: [fn(&mut Metrics); 6] = [
            |m| m.swap_io_quiet = None,
            |m| m.swap_io_quiet = Some(false),
            |m| m.swap_attribution.as_mut().unwrap().psi_some_avg10 = Some(0.01),
            |m| m.active_workers = None,
            |m| m.active_workers = Some(1),
            |m| m.swap_total_bytes = None,
        ];
        for change in changes {
            let mut sample = quiet_linux_swap();
            change(&mut sample);
            let report = evaluate(&sample, &policy);
            assert_eq!(report.state, State::Green);
            assert!(report.allow_background_spawns);
            assert!(!report.idle_swap_candidate);
        }

        let policy = Resources {
            cold_swap_ceiling_mb: Some(6144),
            ..policy
        };
        let report = evaluate(&sample, &policy);
        assert_eq!(report.state, State::Green);
        assert!(!report.idle_swap_candidate);
    }

    #[test]
    fn quiet_swap_never_overrides_a_resource_hold() {
        let changes: [fn(&mut Metrics); 4] = [
            |m| m.active_memory_pressure = None,
            |m| m.active_memory_pressure = Some(true),
            |m| m.ram_used_bytes = Some(14 * GIB),
            |m| m.free_disk_bytes = Some(19 * GIB),
        ];
        for change in changes {
            let mut sample = quiet_linux_swap();
            change(&mut sample);
            let report = evaluate(&sample, &Resources::default());
            assert_eq!(report.state, State::Yellow);
            assert!(!report.allow_background_spawns);
            assert!(!report.idle_swap_candidate);
        }
    }
}
