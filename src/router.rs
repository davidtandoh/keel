//! Pure host and account admission, with a read-only fleet probe adapter.
use crate::{
    accounts, control, factory, governor, probe,
    schema::{self, Fleet, Profile, ProjectFactory},
};
use anyhow::{Result, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    path::PathBuf,
    process::ExitCode,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HostCandidate {
    pub id: String,
    pub profile: String,
    pub reachable: bool,
    pub governor_state: String,
    // Retained for diagnostic/API compatibility; never used to select or admit.
    pub swap_headroom_mb: Option<u64>,
    pub load_1m: Option<f64>,
    pub cpu_cores: Option<u32>,
    pub active_workers: Option<u32>,
    #[serde(default)]
    pub max_concurrent_workers: Option<u32>,
    #[serde(default)]
    pub yellow_background_allowed: bool,
    #[serde(default)]
    pub yellow_max_background_workers: Option<u32>,
}

impl HostCandidate {
    fn hard_rejections(&self, background: bool) -> impl Iterator<Item = &'static str> {
        keel::placement::host_hard_rejections(
            keel::placement::HostAdmissionInput {
                reachable: self.reachable,
                governor_state: self.governor_state.as_str(),
                active_workers: self.active_workers,
                max_concurrent_workers: self.max_concurrent_workers,
                yellow_background_allowed: self.yellow_background_allowed,
                yellow_max_background_workers: self.yellow_max_background_workers,
            },
            background,
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AccountCandidate {
    pub host: String,
    pub profile_id: String,
    pub provider: String,
    pub auth_state: String,
    pub remaining_percent: Option<u8>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RouteRequest {
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub ci_preempt: bool,
    pub provider: Option<String>,
    pub workload: String,
    pub floor: u8,
    pub allowed_profiles: Vec<String>,
    pub allowed_providers: Vec<String>,
    #[serde(default)]
    pub preferred_profile: Option<String>,
    #[serde(default)]
    pub host_affinity: Option<String>,
}

impl RouteRequest {
    fn is_background(&self) -> bool {
        matches!(self.priority.as_deref(), Some("p2" | "p3"))
            || (self.priority.is_none()
                && matches!(self.workload.as_str(), "batch" | "maintenance"))
    }

    pub(crate) fn with_factory(mut self, factory: &ProjectFactory) -> Self {
        self.floor = self.floor.max(factory::MIN_QUOTA_FLOOR);
        self.preferred_profile.clone_from(&factory.coder_profile);
        self.host_affinity.clone_from(&factory.host_affinity);
        self
    }
}

pub(crate) const DEFAULT_FLOOR: u8 = 40;
// An affinity bonus alone cannot offset the green/yellow score gap.
const AFFINITY_BONUS: i64 = 100;
#[derive(Clone, Debug, Serialize)]
pub struct RouteDecision {
    pub decision: &'static str,
    pub host: Option<String>,
    pub profile_id: Option<String>,
    pub provider: Option<String>,
    pub remaining_percent: Option<u8>,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub housekeeping_nudge: Option<String>,
    pub alternatives_rejected: Vec<String>,
}

impl RouteDecision {
    pub fn blocked(reason: &str) -> Self {
        Self {
            decision: "blocked",
            host: None,
            profile_id: None,
            provider: None,
            remaining_percent: None,
            reason: reason.into(),
            housekeeping_nudge: None,
            alternatives_rejected: Vec::new(),
        }
    }
}

pub fn select_route(
    candidates: &[HostCandidate],
    accounts: &[AccountCandidate],
    request: &RouteRequest,
    control: &control::ControlState,
) -> RouteDecision {
    if control.blocks_new_dispatch() {
        return RouteDecision::blocked("control_stop_active");
    }
    let background = request.is_background();
    if request.ci_preempt && background {
        return RouteDecision::blocked("preempted_ci_budget");
    }
    let allowed_providers: HashSet<_> = request.allowed_providers.iter().collect();
    let allowed_profiles: HashSet<_> = request.allowed_profiles.iter().collect();
    let mut rejected = Vec::new();
    let mut eligible = Vec::new();
    let mut best: Option<((bool, bool, i64), &HostCandidate, &AccountCandidate)> = None;
    // Join the two snapshots once. Hosts without an account still get diagnostics.
    let mut account_hosts: HashMap<&str, Option<&HostCandidate>> =
        accounts.iter().map(|a| (a.host.as_str(), None)).collect();
    for host in candidates {
        if let Some(slot) = account_hosts.get_mut(host.id.as_str()) {
            slot.get_or_insert(host);
        } else {
            rejected.extend(
                host.hard_rejections(background)
                    .map(|reason| format!("{}:{reason}", host.id)),
            );
        }
    }
    for account in accounts {
        let Some(host) = account_hosts.get(account.host.as_str()).copied().flatten() else {
            rejected.push(format!(
                "{}:{}:host unavailable",
                account.host, account.profile_id
            ));
            continue;
        };
        let previous = rejected.len();
        rejected.extend(
            host.hard_rejections(background)
                .map(|reason| format!("{}:{}:{reason}", account.host, account.profile_id)),
        );
        if rejected.len() != previous {
            continue;
        }
        if account.auth_state != "signed_in"
            || account
                .remaining_percent
                .is_none_or(|pct| pct > 100 || pct < request.floor)
        {
            rejected.push(format!(
                "{}:{}:authentication or quota floor",
                account.host, account.profile_id
            ));
            continue;
        }
        if request
            .provider
            .as_ref()
            .is_some_and(|provider| provider != &account.provider)
            || (!allowed_providers.is_empty() && !allowed_providers.contains(&account.provider))
            || (!allowed_profiles.is_empty() && !allowed_profiles.contains(&account.profile_id))
        {
            rejected.push(format!(
                "{}:{}:project account boundary",
                account.host, account.profile_id
            ));
            continue;
        }
        let governor = if host.governor_state == "green" {
            300
        } else {
            150
        };
        let load = host
            .load_1m
            .zip(host.cpu_cores)
            .filter(|(_, cores)| *cores > 0)
            .map_or(200, |(load, cores)| {
                if load.is_finite() && load >= 0.0 {
                    (load / f64::from(cores) * 100.0).min(500.0) as i64
                } else {
                    200
                }
            });
        let workers = i64::from(host.active_workers.unwrap_or(20)) * 10;
        let heavy = if request.workload == "heavy" {
            if host.profile == "linux-worker" {
                150
            } else if host.governor_state != "green" || load >= 100 {
                -200
            } else {
                0
            }
        } else {
            0
        };
        let affinity = if request.host_affinity.as_ref() == Some(&host.id) {
            AFFINITY_BONUS
        } else {
            0
        };
        let score = (
            !background || host.governor_state == "green",
            request.preferred_profile.as_ref() == Some(&account.profile_id),
            governor + heavy - load - workers
                + affinity
                + i64::from(account.remaining_percent.unwrap_or(0)) / 10,
        );
        eligible.push((host.id.as_str(), account.profile_id.as_str()));
        let replace = best
            .as_ref()
            .is_none_or(|(prior, prior_host, prior_account)| {
                score > *prior
                    || (score == *prior
                        && (&host.id, &account.profile_id)
                            < (&prior_host.id, &prior_account.profile_id))
            });
        if replace {
            best = Some((score, host, account));
        }
    }
    match best {
        Some((_, host, account)) => {
            rejected.extend(
                eligible
                    .into_iter()
                    .filter(|(host_id, profile_id)| {
                        *host_id != host.id || *profile_id != account.profile_id
                    })
                    .map(|(host_id, profile_id)| format!("{host_id}:{profile_id}:lower score")),
            );
            let housekeeping_nudge = (background && host.governor_state == "yellow").then(|| {
                "selected soft-Yellow host under throttled capacity; run `keel housekeep --dry-run --json`"
                    .to_owned()
            });
            RouteDecision {
                decision: "selected",
                host: Some(host.id.clone()),
                profile_id: Some(account.profile_id.clone()),
                provider: Some(account.provider.clone()),
                remaining_percent: account.remaining_percent,
                reason: "eligible account on highest scoring reachable host".into(),
                housekeeping_nudge,
                alternatives_rejected: rejected,
            }
        }
        None => RouteDecision {
            decision: "blocked",
            host: None,
            profile_id: None,
            provider: None,
            remaining_percent: None,
            reason: "no eligible host and account meet the project boundary and quota floor".into(),
            housekeeping_nudge: None,
            alternatives_rejected: rejected,
        },
    }
}

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long)]
    pub factory: Option<String>,
    #[arg(long, value_parser = ["claude", "codex"])]
    pub provider: Option<String>,
    #[arg(long, value_parser = ["normal", "light", "standard", "heavy", "batch", "maintenance"])]
    pub workload: Option<String>,
    #[arg(long, value_parser = ["p0", "p1", "p2", "p3"])]
    pub priority: Option<String>,
    #[arg(long, default_value_t = DEFAULT_FLOOR)]
    pub floor: u8,
    #[arg(long)]
    pub json: bool,
}
/// Probe billing only for eligible low-priority work, once per admission.
pub(crate) fn check_ci_budget(
    fleet: &Fleet,
    request: &mut RouteRequest,
    selected: RouteDecision,
) -> Result<RouteDecision> {
    if selected.decision == "selected"
        && request.is_background()
        && (fleet
            .ci_budget
            .as_ref()
            .is_some_and(|budget| budget.skip_ci_active)
            || crate::ci_budget::collect(Some(fleet)).preemption_active)
    {
        request.ci_preempt = true;
        return Ok(select_route(&[], &[], request, &control::state()?));
    }
    Ok(selected)
}

pub fn route(fleet: &Fleet, request: &RouteRequest) -> Result<RouteDecision> {
    route_for_host(fleet, request, None)
}

pub fn route_for_host(
    fleet: &Fleet,
    request: &RouteRequest,
    host_filter: Option<&str>,
) -> Result<RouteDecision> {
    if control::state()?.blocks_new_dispatch() {
        return Ok(RouteDecision::blocked("control_stop_active"));
    }
    let checks = accounts::collect(Some(fleet));
    route_with_accounts_for_host(fleet, request, checks, host_filter)
}

pub(crate) fn route_with_accounts(
    fleet: &Fleet,
    request: &RouteRequest,
    checks: accounts::Report,
) -> Result<RouteDecision> {
    route_with_accounts_for_host(fleet, request, checks, None)
}

fn route_with_accounts_for_host(
    fleet: &Fleet,
    request: &RouteRequest,
    checks: accounts::Report,
    host_filter: Option<&str>,
) -> Result<RouteDecision> {
    if control::state()?.blocks_new_dispatch() {
        return Ok(RouteDecision::blocked("control_stop_active"));
    }
    let accounts = checks
        .profiles
        .into_iter()
        .map(|profile| AccountCandidate {
            host: profile.host,
            profile_id: profile.id,
            provider: profile.harness,
            auth_state: profile.auth_state,
            remaining_percent: profile.remaining_percent,
        })
        .collect::<Vec<_>>();
    let hosts = std::thread::scope(|scope| {
        #[expect(
            clippy::needless_collect,
            reason = "spawn every host probe before joining any thread"
        )]
        let probes: Vec<_> = fleet
            .hosts
            .iter()
            .filter(|(id, _)| host_filter.is_none_or(|selected| selected == id.as_str()))
            .map(|(id, host)| {
                scope.spawn(move || {
                    let system = probe::probe_host(&host.connection).ok();
                    let evaluation = system
                        .as_ref()
                        .map(|system| governor::evaluate(&system.metrics, &host.resources));
                    let state = evaluation.as_ref().map(|eval| eval.state);
                    let yellow_background_allowed = evaluation.as_ref().is_some_and(|eval| {
                        eval.state == governor::State::Yellow && eval.allow_background_spawns
                    });
                    let metrics = system.as_ref().map(|system| &system.metrics);
                    HostCandidate {
                        id: id.clone(),
                        profile: match host.profile {
                            Profile::Laptop => "laptop",
                            Profile::Station => "station",
                            Profile::LinuxWorker => "linux-worker",
                        }
                        .into(),
                        reachable: system.is_some(),
                        governor_state: match state {
                            Some(governor::State::Green) => "green",
                            Some(governor::State::Yellow) => "yellow",
                            Some(governor::State::Red) => "red",
                            None => "unavailable",
                        }
                        .into(),
                        swap_headroom_mb: metrics.and_then(|m| m.swap_used_bytes).map(|used| {
                            u64::from(host.resources.max_swap_mb).saturating_sub(used / schema::MIB)
                        }),
                        load_1m: metrics.and_then(|m| m.load_1m),
                        cpu_cores: metrics.and_then(|m| m.cpu_cores),
                        active_workers: metrics.and_then(|m| m.active_workers),
                        max_concurrent_workers: Some(u32::from(
                            host.resources.max_concurrent_workers,
                        )),
                        yellow_background_allowed,
                        yellow_max_background_workers: Some(u32::from(
                            host.resources.yellow_max_background_workers,
                        )),
                    }
                })
            })
            .collect();
        probes
            .into_iter()
            .filter_map(|probe| probe.join().ok())
            .collect::<Vec<_>>()
    });
    Ok(select_route(&hosts, &accounts, request, &control::state()?))
}
pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    ensure!(options.floor <= 100, "quota floor out of range");
    let fleet = schema::load(&options.config)?;
    let factory = options
        .factory
        .as_deref()
        .map(|id| factory::lookup(&fleet, id))
        .transpose()?;
    let mut request = RouteRequest {
        priority: options.priority,
        ci_preempt: crate::ci_budget::collect(Some(&fleet)).preemption_active,
        provider: options.provider,
        workload: options
            .workload
            .unwrap_or_else(|| factory.map_or("normal", |f| f.workload.as_str()).into()),
        floor: options.floor,
        allowed_profiles: Vec::new(),
        allowed_providers: Vec::new(),
        preferred_profile: None,
        host_affinity: None,
    };
    if let Some(factory) = factory {
        request = request.with_factory(factory);
    }
    let decision = route(&fleet, &request)?;
    crate::json(out, &decision)?;
    Ok(if decision.decision == "selected" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    fn host(id: &str, state: &str) -> HostCandidate {
        HostCandidate {
            id: id.into(),
            profile: "station".into(),
            reachable: true,
            governor_state: state.into(),
            swap_headroom_mb: Some(4096),
            load_1m: Some(0.0),
            cpu_cores: Some(8),
            active_workers: Some(1),
            max_concurrent_workers: Some(2),
            yellow_background_allowed: false,
            yellow_max_background_workers: None,
        }
    }

    fn account(host: &str, profile: &str) -> AccountCandidate {
        AccountCandidate {
            host: host.into(),
            profile_id: profile.into(),
            provider: "codex".into(),
            auth_state: "signed_in".into(),
            remaining_percent: Some(80),
        }
    }

    #[test]
    fn routing_ignores_swap_capacity_and_missing_values() {
        for (first, second) in [(None, Some(4096)), (Some(0), None), (Some(1), Some(4096))] {
            let mut hosts = [host("first", "green"), host("second", "green")];
            hosts[0].swap_headroom_mb = first;
            hosts[1].swap_headroom_mb = second;
            let selected = select_route(
                &hosts,
                &[account("first", "same"), account("second", "same")],
                &request(None, "heavy"),
                &control::ControlState::default(),
            );
            assert_eq!(selected.host.as_deref(), Some("first"));
        }
    }

    fn request(priority: Option<&str>, workload: &str) -> RouteRequest {
        RouteRequest {
            priority: priority.map(str::to_owned),
            ci_preempt: false,
            provider: None,
            workload: workload.into(),
            floor: DEFAULT_FLOOR,
            allowed_profiles: Vec::new(),
            allowed_providers: Vec::new(),
            preferred_profile: None,
            host_affinity: None,
        }
    }

    #[test]
    fn background_admission_precedes_profile_preference_and_affinity() {
        let hosts = [host("station", "yellow"), host("worker", "green")];
        let accounts = [account("station", "preferred"), account("worker", "backup")];
        let mut request = request(Some("p2"), "normal");
        request.preferred_profile = Some("preferred".into());
        request.host_affinity = Some("station".into());
        let decision = select_route(&hosts, &accounts, &request, &Default::default());
        assert_eq!(decision.host.as_deref(), Some("worker"));
        assert_eq!(decision.profile_id.as_deref(), Some("backup"));
        assert_eq!(
            decision.alternatives_rejected,
            ["station:preferred:governor_yellow"]
        );
    }

    #[test]
    fn standalone_yellow_holds_only_low_priority_work() {
        let hosts = [host("local", "yellow")];
        let accounts = [account("local", "ready")];
        for (priority, workload, expected) in [
            (Some("p2"), "normal", "blocked"),
            (Some("p3"), "normal", "blocked"),
            (None, "maintenance", "blocked"),
            (None, "batch", "blocked"),
            (Some("p0"), "batch", "selected"),
            (Some("p1"), "maintenance", "selected"),
            (None, "normal", "selected"),
        ] {
            let decision = select_route(
                &hosts,
                &accounts,
                &request(priority, workload),
                &Default::default(),
            );
            assert_eq!(decision.decision, expected, "{priority:?} {workload}");
            if expected == "blocked" {
                assert!(decision.host.is_none() && decision.profile_id.is_none());
                assert_eq!(
                    decision.alternatives_rejected,
                    ["local:ready:governor_yellow"]
                );
            } else {
                assert_eq!(decision.host.as_deref(), Some("local"));
                assert_eq!(decision.profile_id.as_deref(), Some("ready"));
            }
        }
    }

    #[test]
    fn ineligible_hosts_are_diagnosable_even_without_an_account() {
        let mut request = request(Some("p2"), "normal");
        request.preferred_profile = Some("preferred".into());
        let accounts = [account("worker", "preferred")];
        for (state, reachable, reason) in [
            ("red", true, "governor_red"),
            ("green", false, "host unavailable"),
            ("unavailable", true, "host unavailable"),
            ("unexpected", true, "governor_unknown"),
        ] {
            let mut host = host("worker", state);
            host.reachable = reachable;
            let hosts = [host];
            for profiles in [accounts.as_slice(), &[]] {
                let decision = select_route(&hosts, profiles, &request, &Default::default());
                assert_eq!(decision.decision, "blocked");
                assert!(decision.host.is_none());
                let candidate = if profiles.is_empty() {
                    "worker"
                } else {
                    "worker:preferred"
                };
                assert_eq!(
                    decision.alternatives_rejected,
                    [format!("{candidate}:{reason}")]
                );
            }
        }
    }

    #[test]
    fn capped_green_requires_a_known_free_slot_for_background_work() {
        let mut hosts = [host("local", "green")];
        let accounts = [account("local", "ready")];
        for (active, cap, priority, rejection) in [
            (None, Some(2), "p2", Some("worker_count_unknown")),
            (Some(2), Some(2), "p2", Some("worker_cap_reached")),
            (Some(1), Some(2), "p2", None),
            (None, None, "p2", None),
            (None, Some(2), "p1", None),
            (Some(2), Some(2), "p1", Some("worker_cap_reached")),
        ] {
            hosts[0].active_workers = active;
            hosts[0].max_concurrent_workers = cap;
            let decision = select_route(
                &hosts,
                &accounts,
                &request(Some(priority), "normal"),
                &Default::default(),
            );
            if let Some(reason) = rejection {
                assert_eq!(decision.decision, "blocked");
                assert_eq!(
                    decision.alternatives_rejected,
                    [format!("local:ready:{reason}")]
                );
            } else {
                assert_eq!(decision.host.as_deref(), Some("local"));
            }
        }
    }

    #[test]
    fn recovered_capacity_still_requires_stop_and_budget_clearance() {
        let mut hosts = [host("local", "yellow")];
        let accounts = [account("local", "ready")];
        let mut request = request(Some("p2"), "normal");
        let mut control = control::ControlState::default();
        assert_eq!(
            select_route(&hosts, &accounts, &request, &control).decision,
            "blocked"
        );
        hosts[0].governor_state = "green".into();
        control.block_new = true;
        request.ci_preempt = true;
        assert_eq!(
            select_route(&hosts, &accounts, &request, &control).reason,
            "control_stop_active"
        );
        control.block_new = false;
        assert_eq!(
            select_route(&hosts, &accounts, &request, &control).reason,
            "preempted_ci_budget"
        );
        request.ci_preempt = false;
        assert_eq!(
            select_route(&hosts, &accounts, &request, &control)
                .host
                .as_deref(),
            Some("local")
        );
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "measure the 1 ms decision budget with --release"
    )]
    fn mixed_fleet_decision_under_one_millisecond() {
        use std::{
            hint::black_box,
            time::{Duration, Instant},
        };
        let mut hosts = Vec::new();
        let mut accounts = Vec::new();
        for i in 0..32 {
            let id = format!("host-{i:02}");
            hosts.push(host(&id, if i % 4 == 0 { "yellow" } else { "green" }));
            for j in 0..4 {
                accounts.push(account(&id, &format!("profile-{j}")));
            }
        }
        let mut request = request(Some("p2"), "normal");
        request.allowed_providers = vec!["codex".into()];
        request.allowed_profiles = (0..4).map(|j| format!("profile-{j}")).collect();
        let control = control::ControlState::default();
        let decide = || select_route(black_box(&hosts), black_box(&accounts), &request, &control);
        let result = decide();
        assert_eq!(result.host.as_deref(), Some("host-01"));
        assert_eq!(result.profile_id.as_deref(), Some("profile-0"));
        assert_eq!(result.alternatives_rejected.len(), 127);

        // Median of batch means limits timer noise and isolated scheduling delays.
        let mut samples = [Duration::ZERO; 9];
        for sample in &mut samples {
            let start = Instant::now();
            for _ in 0..32 {
                black_box(decide());
            }
            *sample = start.elapsed() / 32;
        }
        samples.sort_unstable();
        let median = samples[samples.len() / 2];
        eprintln!("32 hosts, 128 accounts: {median:?} per decision (median batch)");
        assert!(median < Duration::from_millis(1), "{median:?} per decision");
    }

    #[test]
    fn priority_preemption_preserves_urgent_admission() -> Result<()> {
        let hosts = [host("worker", "green")];
        let accounts = [account("worker", "ready")];
        let mut request: RouteRequest = serde_json::from_value(serde_json::json!({
            "provider": null, "workload": "normal", "floor": 40,
            "allowed_profiles": [], "allowed_providers": []
        }))?;
        assert!(!request.ci_preempt);
        assert!(request.priority.is_none());
        for priority in [None, Some("p0"), Some("p1"), Some("p2"), Some("p3")] {
            request.priority = priority.map(str::to_owned);
            for workload in ["normal", "batch", "maintenance"] {
                request.workload = workload.into();
                for preempt in [false, true] {
                    request.ci_preempt = preempt;
                    let blocked = preempt
                        && (matches!(priority, Some("p2" | "p3"))
                            || (priority.is_none() && workload != "normal"));
                    let decision = select_route(
                        &hosts,
                        &accounts,
                        &request,
                        &control::ControlState::default(),
                    );
                    assert_eq!(
                        decision.decision,
                        if blocked { "blocked" } else { "selected" }
                    );
                    if blocked {
                        assert_eq!(decision.reason, "preempted_ci_budget");
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn quota_boundary_and_heavy_spill_are_deterministic() {
        let hosts = vec![
            HostCandidate {
                id: "workstation".into(),
                profile: "laptop".into(),
                reachable: true,
                governor_state: "red".into(),
                swap_headroom_mb: Some(0),
                load_1m: Some(8.0),
                cpu_cores: Some(4),
                active_workers: Some(4),
                max_concurrent_workers: None,
                yellow_background_allowed: false,
                yellow_max_background_workers: None,
            },
            HostCandidate {
                id: "worker".into(),
                profile: "linux-worker".into(),
                reachable: true,
                governor_state: "green".into(),
                swap_headroom_mb: Some(4096),
                load_1m: Some(1.0),
                cpu_cores: Some(8),
                active_workers: Some(0),
                max_concurrent_workers: None,
                yellow_background_allowed: false,
                yellow_max_background_workers: None,
            },
        ];
        let accounts = vec![
            AccountCandidate {
                host: "workstation".into(),
                profile_id: "stale".into(),
                provider: "claude".into(),
                auth_state: "stale".into(),
                remaining_percent: Some(100),
            },
            AccountCandidate {
                host: "worker".into(),
                profile_id: "locked".into(),
                provider: "claude".into(),
                auth_state: "keychain_locked".into(),
                remaining_percent: Some(100),
            },
            AccountCandidate {
                host: "worker".into(),
                profile_id: "ready".into(),
                provider: "codex".into(),
                auth_state: "signed_in".into(),
                remaining_percent: Some(80),
            },
        ];
        let mut request = RouteRequest {
            priority: None,
            ci_preempt: false,
            provider: None,
            workload: "heavy".into(),
            floor: 40,
            allowed_profiles: Vec::new(),
            allowed_providers: Vec::new(),
            preferred_profile: None,
            host_affinity: None,
        };
        let selected = select_route(
            &hosts,
            &accounts,
            &request,
            &control::ControlState::default(),
        );
        assert_eq!(selected.host.as_deref(), Some("worker"));
        assert_eq!(selected.profile_id.as_deref(), Some("ready"));
        request.allowed_providers = vec!["claude".into()];
        assert_eq!(
            select_route(
                &hosts,
                &accounts,
                &request,
                &control::ControlState::default()
            )
            .decision,
            "blocked"
        );
        request.allowed_providers.clear();
        request.allowed_profiles = vec!["stale".into()];
        assert_eq!(
            select_route(
                &hosts,
                &accounts,
                &request,
                &control::ControlState::default()
            )
            .decision,
            "blocked"
        );
    }

    #[test]
    fn worker_cap_counts_every_registered_harness() -> Result<()> {
        let accounts = [account("local", "ready")];
        for (listing, blocked) in [
            ("1 sh\n2 omnigent\n", false),
            ("1 agy\n2 sh\n", false),
            ("1 agy\n2 kiro-cli\n", true),
            ("1 antigravity\n2 kiro-cli-chat\n", true),
        ] {
            let mut local = host("local", "green");
            local.active_workers = crate::probe::tests::count_workers(listing, "", "0")?;
            let decision = select_route(
                &[local],
                &accounts,
                &request(Some("p2"), "normal"),
                &Default::default(),
            );
            assert_eq!(decision.decision == "blocked", blocked, "{listing}");
            if blocked {
                assert_eq!(
                    decision.alternatives_rejected,
                    ["local:ready:worker_cap_reached"]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn spec_20_graduated_yellow_admission_and_strict_green_ranking() {
        let mut green = host("worker", "green");
        green.active_workers = Some(0);
        let mut soft_yellow = host("station", "yellow");
        soft_yellow.active_workers = Some(0);
        soft_yellow.yellow_background_allowed = true;
        soft_yellow.yellow_max_background_workers = Some(1);

        let accounts = [account("station", "preferred"), account("worker", "other")];
        let mut req = request(Some("p2"), "maintenance");
        req.preferred_profile = Some("preferred".into());
        req.host_affinity = Some("station".into());

        // 1. Green strictly beats soft-Yellow even with profile preference + affinity bonus.
        let decision = select_route(
            &[soft_yellow.clone(), green],
            &accounts,
            &req,
            &control::ControlState::default(),
        );
        assert_eq!(decision.decision, "selected");
        assert_eq!(decision.host.as_deref(), Some("worker"));
        assert!(decision.housekeeping_nudge.is_none());

        // 2. When no Green host is eligible, opt-in soft-Yellow admits within cap and emits nudge.
        let selected_yellow = select_route(
            &[soft_yellow.clone()],
            &accounts,
            &req,
            &control::ControlState::default(),
        );
        assert_eq!(selected_yellow.decision, "selected");
        assert_eq!(selected_yellow.host.as_deref(), Some("station"));
        assert!(selected_yellow.housekeeping_nudge.is_some());

        // 3. Soft-Yellow cap reached or missing active_workers holds.
        let mut capped = soft_yellow.clone();
        capped.active_workers = Some(1);
        assert_eq!(
            select_route(
                &[capped],
                &accounts,
                &req,
                &control::ControlState::default()
            )
            .decision,
            "blocked"
        );
        let mut missing_count = soft_yellow;
        missing_count.active_workers = None;
        assert_eq!(
            select_route(
                &[missing_count],
                &accounts,
                &req,
                &control::ControlState::default()
            )
            .decision,
            "blocked"
        );

        // 4. Red, unavailable, and unknown host states remain hard-blocked even if flags are set.
        for bad_state in ["red", "unavailable", "unknown"] {
            let mut bad = host("station", bad_state);
            bad.active_workers = Some(0);
            bad.yellow_background_allowed = true;
            bad.yellow_max_background_workers = Some(1);
            assert_eq!(
                select_route(&[bad], &accounts, &req, &control::ControlState::default()).decision,
                "blocked",
                "{bad_state} must stay hard-blocked"
            );
        }

        // 5. Foreground urgent p0 request on Yellow stays eligible without housekeeping nudge.
        let fg = request(Some("p0"), "normal");
        let fg_decision = select_route(
            &[host("station", "yellow")],
            &accounts,
            &fg,
            &control::ControlState::default(),
        );
        assert_eq!(fg_decision.decision, "selected");
        assert!(fg_decision.housekeeping_nudge.is_none());
    }

    #[test]
    fn spec_20_router_admission_budget_32_hosts_128_accounts() {
        let mut hosts = Vec::with_capacity(32);
        let mut accounts = Vec::with_capacity(128);
        for h in 0..32_usize {
            let host_id = format!("host-{h:02}");
            let mut candidate = host(&host_id, if h % 3 == 0 { "green" } else { "yellow" });
            candidate.active_workers = Some(0);
            candidate.yellow_background_allowed = h % 3 == 1;
            candidate.yellow_max_background_workers = Some(1);
            hosts.push(candidate);
            for a in 0..4_usize {
                accounts.push(AccountCandidate {
                    host: host_id.clone(),
                    profile_id: format!("acct-{h:02}-{a}"),
                    provider: if a % 2 == 0 { "codex" } else { "claude" }.into(),
                    auth_state: "signed_in".into(),
                    remaining_percent: Some(60 + ((h + a) % 40) as u8),
                });
            }
        }
        let req = request(Some("p2"), "batch");
        let ctrl = control::ControlState::default();
        let start = std::time::Instant::now();
        let iterations = 20_u32;
        for _ in 0..iterations {
            let decision = select_route(&hosts, &accounts, &req, &ctrl);
            assert_eq!(decision.decision, "selected");
        }
        let per_call = start.elapsed() / iterations;
        assert!(
            per_call < std::time::Duration::from_millis(1),
            "routing 32 hosts / 128 accounts exceeded 1 ms budget: {per_call:?}"
        );
    }
}
