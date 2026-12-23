//! Bounded evidence projection for the CLI and MCP advisor.
use std::cmp::Reverse;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use anyhow::Result;
use clap::Args;
use serde::{Deserialize, Serialize};

use crate::governor::{self, State};
use crate::schema::{Fleet, KnowledgeAdapter, Resources};
use crate::{HostReport, ProbeResult, backpass, component, kb, method, probe, quota};

const SAMPLE_LIMIT: usize = 15;
const COMMAND_ARG_BYTES: usize = 256;

pub fn refresh_control(packet: &mut serde_json::Value, control: &crate::control::ControlState) {
    let Ok(resource_advice) =
        serde_json::from_value::<ResourceAdvice>(packet["resource_advice"].clone())
    else {
        return;
    };
    let Some(admission) = packet
        .get_mut("fleet_health")
        .and_then(|health| health.get_mut("governor"))
    else {
        return;
    };
    governor::refresh_serialized_admission(admission, control);
    let state = serde_json::from_value(admission["state"].clone()).unwrap_or(State::Red);
    let stop_reason = control
        .blocks_new_dispatch()
        .then(|| admission["reasons"][0].as_str())
        .flatten();
    let recommendation = local_recommendation(state, stop_reason, &resource_advice);
    let Some(rows) = packet["prioritized_recommendations"].as_array_mut() else {
        return;
    };
    let title = "Review local resource pressure";
    rows.retain(|row| row["title"] != title);
    if let Some(row) = recommendation {
        rows.insert(0, serde_json::json!(row));
        rows.sort_by_key(|row| match row["priority"].as_str() {
            Some("high") => 0,
            Some("medium") => 1,
            _ => 2,
        });
    }
}

#[derive(Args)]
pub struct AdviseOptions {
    #[command(flatten)]
    pub options: crate::Options,
    /// Skip SSH and cross-host tool comparison.
    #[arg(long)]
    pub local_only: bool,
    /// Collect live quota evidence for the operator report.
    #[arg(long)]
    pub operator_evidence: bool,
}

#[derive(Serialize)]
struct AdvisorPacket<'a> {
    resource_advice: ResourceAdvice,
    fleet_health: FleetHealth<'a>,
    drift: Drift<'a>,
    method_and_skills: MethodAndSkills<'a>,
    backpass_hygiene: BackpassHygiene,
    prioritized_recommendations: Vec<Recommendation>,
}

/// Skill and instruction hygiene summary aligned with `MethodSummary` coverage.
///
/// - `active_skills`: skills with `invocations_30d > 0` and no review flags.
/// - `dormant_skills`: skills with `invocations_total > 0` and `invocations_30d == 0`.
/// - `not_seen_in_sample`: skills with `invocations_total == 0` under partial coverage.
/// - `unused_skills`: skills with `invocations_total == 0` under complete coverage.
/// - `high_friction_skills`: skills flagged `review_needed`.
/// - `legacy_dormant_skills`: pre-Spec-26 `backpass::HygieneSummary.dormant_skills`.
#[derive(Default, Serialize)]
struct BackpassHygiene {
    l0_candidates: usize,
    dormant_skills: usize,
    oversized_instructions: usize,
    high_friction_skills: usize,
    active_skills: usize,
    not_seen_in_sample: usize,
    unused_skills: usize,
    legacy_dormant_skills: usize,
}

#[derive(Serialize)]
struct FleetHealth<'a> {
    governor: Admission,
    hosts: Vec<HostHealth<'a>>,
    quota: &'a quota::Summary,
}

#[derive(Serialize)]
struct Admission {
    state: State,
    reasons: Vec<String>,
    stopped: bool,
    resource_admission: Option<governor::ResourceAdmission>,
}

#[derive(Serialize)]
struct HostHealth<'a> {
    id: &'a str,
    connection: &'static str,
    reachability: &'static str,
    warnings: Vec<Warning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    swap_attribution: Option<&'a probe::SwapAttribution>,
    diagnostic_status: &'static str,
}

#[derive(Serialize)]
struct Warning {
    severity: State,
    reason: String,
}

#[derive(Serialize)]
struct Drift<'a> {
    tools: ToolDrift<'a>,
    instructions: Vec<InstructionDrift<'a>>,
}

#[derive(Serialize)]
struct ToolDrift<'a> {
    status: &'static str,
    count: usize,
    lagging_tool_names: Vec<&'static str>,
    remediation: Vec<Remediation<'a>>,
}

#[derive(Serialize)]
struct Remediation<'a> {
    tool: &'static str,
    host: Option<&'a str>,
    argv: Vec<String>,
    requires_owner_approval: bool,
}

#[derive(Serialize)]
struct InstructionDrift<'a> {
    harness: &'static str,
    path: &'a str,
}

#[derive(Serialize)]
struct MethodAndSkills<'a> {
    active_skill_count: usize,
    unobserved_skill_count: usize,
    not_seen_in_sample_count: usize,
    unused_skill_count: usize,
    review_needed_skill_count: usize,
    review_needed_skills: Vec<&'a str>,
    dormant_skill_count: usize,
    dormant_skill_sample: Vec<&'a str>,
    telemetry_coverage: &'a method::telemetry::TelemetryCoverage,
    knowledge_base: Option<Knowledge<'a>>,
}

#[derive(Serialize)]
struct Knowledge<'a> {
    canonical_decisions: usize,
    canonical_lessons: usize,
    pending_proposals: PendingProposals<'a>,
    stale_citation_count: Option<usize>,
}

#[derive(Serialize)]
struct PendingProposals<'a> {
    count: usize,
    ids: Vec<&'a str>,
}

impl<'a> From<&'a kb::QueueSummary> for Knowledge<'a> {
    fn from(summary: &'a kb::QueueSummary) -> Self {
        Self {
            canonical_decisions: summary.decisions,
            canonical_lessons: summary.lessons,
            pending_proposals: PendingProposals {
                count: summary.pending_ids.len(),
                ids: summary
                    .pending_ids
                    .iter()
                    .take(SAMPLE_LIMIT)
                    .map(String::as_str)
                    .collect(),
            },
            stale_citation_count: summary.stale_citation_count,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Priority {
    High,
    Medium,
    Low,
}

impl Priority {
    fn label(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

fn state_label(state: State) -> &'static str {
    match state {
        State::Green => "GREEN",
        State::Yellow => "YELLOW",
        State::Red => "RED",
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Category {
    FleetHealth,
    ToolDrift,
    InstructionDrift,
    SkillReview,
    SkillRetirement,
    BackpassHygiene,
    KbCuration,
    ProviderAuth,
}

#[derive(Serialize)]
struct Recommendation {
    priority: Priority,
    category: Category,
    title: &'static str,
    evidence: String,
    suggested_action: String,
}

/// Preserve the exact resource evidence and config-qualified action across stops.
#[derive(Serialize, Deserialize)]
struct ResourceAdvice {
    evidence: String,
    suggested_action: String,
}

fn resource_advice(fleet: &FleetHealth<'_>, config: Option<&str>) -> ResourceAdvice {
    let reasons = &fleet.governor.reasons[usize::from(fleet.governor.stopped)..];
    let mut evidence = reasons.join("; ");
    if reasons.iter().any(|reason| reason.starts_with("swap "))
        && let Some(attr) = fleet
            .hosts
            .iter()
            .find(|host| host.connection == "local")
            .and_then(|host| host.swap_attribution)
        && !attr.summary.is_empty()
    {
        evidence = format!("{evidence}; {}", attr.summary);
    }
    ResourceAdvice {
        evidence,
        suggested_action: format!(
            "keel inspect --clean --dry-run{}",
            config
                .map(|config| format!(" --config {}", crate::process::shell_word(config)))
                .unwrap_or_default()
        ),
    }
}

fn local_recommendation(
    state: State,
    stop_reason: Option<&str>,
    resource: &ResourceAdvice,
) -> Option<Recommendation> {
    (state != State::Green).then(|| Recommendation {
        priority: if state == State::Red {
            Priority::High
        } else {
            Priority::Medium
        },
        category: Category::FleetHealth,
        title: "Review local resource pressure",
        evidence: match stop_reason {
            Some(reason) if resource.evidence.is_empty() => reason.to_owned(),
            Some(reason) => format!("{reason}; {}", resource.evidence),
            None => resource.evidence.clone(),
        },
        suggested_action: if stop_reason.is_some() {
            crate::control::RESUME_HINT.into()
        } else {
            resource.suggested_action.clone()
        },
    })
}

fn fleet_health<'a>(
    fleet: Option<&Fleet>,
    reports: &'a [HostReport<probe::System>],
    local: &crate::HostProbe<'_>,
    quota: &'a quota::Summary,
) -> FleetHealth<'a> {
    let defaults = Resources::default();
    let fallback = probe::Metrics::default();
    let control = crate::control::admission_state();
    let initial = governor::effective_admission(&control, governor::evaluate(&fallback, &defaults));
    let mut admission = Admission {
        state: initial.state,
        reasons: initial.reasons,
        stopped: initial.stopped,
        resource_admission: initial.resource_admission,
    };
    let hosts = reports
        .iter()
        .map(|report| {
            let model = match report.connection {
                "local" => local.model,
                _ => fleet.and_then(|fleet| fleet.hosts.get(&report.id)),
            };
            let policy = model.map_or(&defaults, |host| &host.resources);
            let data = match &report.result {
                ProbeResult::Available { data } => Some(data),
                ProbeResult::Unavailable { .. } => None,
            };
            if report.connection == "local" {
                let metrics = data.map_or(&fallback, |data| &data.metrics);
                let governor =
                    governor::effective_admission(&control, governor::evaluate(metrics, policy));
                admission.state = governor.state;
                admission.reasons = governor.reasons;
                admission.stopped = governor.stopped;
                admission.resource_admission = governor.resource_admission;
                if data.is_none() {
                    admission.reasons.push("local probe unavailable".into());
                }
            }
            let swap_attribution = data.and_then(|data| data.metrics.swap_attribution.as_ref());
            let warnings = data
                .iter()
                .flat_map(|data| governor::storage_pressure(&data.metrics, policy))
                .map(|(severity, reason)| Warning { severity, reason })
                .collect();
            HostHealth {
                id: &report.id,
                connection: report.connection,
                reachability: if data.is_some() {
                    "reachable"
                } else {
                    "unavailable"
                },
                warnings,
                swap_attribution,
                diagnostic_status: report.diagnostic_status.unwrap_or("unavailable"),
            }
        })
        .collect();
    FleetHealth {
        governor: admission,
        hosts,
        quota,
    }
}

fn safe_arg(arg: &str) -> bool {
    arg.len() <= COMMAND_ARG_BYTES
        && crate::local_file::display_metadata(arg, COMMAND_ARG_BYTES)
            .is_some_and(|text| text == arg)
}

fn tool_drift<'a>(
    fleet: Option<&Fleet>,
    reports: &'a [HostReport<probe::System>],
    config: Option<&str>,
) -> ToolDrift<'a> {
    let Some(fleet) = fleet else {
        return ToolDrift {
            status: "skipped",
            count: 0,
            lagging_tool_names: Vec::new(),
            remediation: Vec::new(),
        };
    };
    // A fleet rollout command needs a display-safe path to be actionable.
    let (tools, unavailable) =
        component::fleet_tool_drift(fleet, reports, config.unwrap_or_default(), None);
    let status = if !unavailable.is_empty() {
        "partial"
    } else if fleet.hosts.len() < 2 {
        "insufficient_hosts"
    } else {
        "compared"
    };
    let count = tools.len();
    let lagging_tool_names = tools.keys().copied().collect();
    let mut remediation = Vec::new();
    for (tool, drift) in tools {
        let rollout = config.and(drift.argv).map(|argv| (None, argv));
        let host_commands = drift
            .hosts
            .into_iter()
            .filter_map(|(host, action)| Some((Some(host), action.argv?)));
        remediation.extend(
            rollout
                .into_iter()
                .chain(host_commands)
                .filter(|(_, argv)| argv.iter().all(|arg| safe_arg(arg)))
                .take(SAMPLE_LIMIT - remediation.len())
                .map(|(host, argv)| Remediation {
                    tool,
                    host,
                    argv,
                    requires_owner_approval: true,
                }),
        );
    }
    ToolDrift {
        status,
        count,
        lagging_tool_names,
        remediation,
    }
}

fn method_health(summary: &method::MethodSummary, kb_supported: bool) -> MethodAndSkills<'_> {
    let mut result = MethodAndSkills {
        active_skill_count: 0,
        unobserved_skill_count: 0,
        not_seen_in_sample_count: 0,
        unused_skill_count: 0,
        review_needed_skill_count: 0,
        review_needed_skills: Vec::new(),
        dormant_skill_count: 0,
        dormant_skill_sample: Vec::new(),
        telemetry_coverage: &summary.telemetry_coverage,
        knowledge_base: summary
            .kb
            .as_ref()
            .filter(|_| kb_supported)
            .map(Knowledge::from),
    };
    let mut review = Vec::new();
    for (name, coverage_status, recent, _) in summary.skill_coverage() {
        match coverage_status {
            "active" => result.active_skill_count += 1,
            "review_needed" => review.push((Reverse(recent), name)),
            "dormant" => {
                result.dormant_skill_count += 1;
                if result.dormant_skill_sample.len() < SAMPLE_LIMIT {
                    result.dormant_skill_sample.push(name);
                }
            }
            "not_seen_in_sample" => {
                result.not_seen_in_sample_count += 1;
                result.unobserved_skill_count += 1;
            }
            "unused" => {
                result.unused_skill_count += 1;
                result.unobserved_skill_count += 1;
            }
            _ => result.unobserved_skill_count += 1,
        }
    }
    review.sort_unstable();
    result.review_needed_skill_count = review.len();
    result.review_needed_skills = review
        .into_iter()
        .take(SAMPLE_LIMIT)
        .map(|(_, name)| name)
        .collect();
    result
}

fn aligned_backpass_hygiene(
    summary: &method::MethodSummary,
    legacy: &backpass::HygieneSummary,
) -> BackpassHygiene {
    let mut hygiene = BackpassHygiene {
        oversized_instructions: legacy.oversized_instructions,
        legacy_dormant_skills: legacy.dormant_skills,
        ..BackpassHygiene::default()
    };
    for (_, coverage_status, _, _) in summary.skill_coverage() {
        match coverage_status {
            "active" => hygiene.active_skills += 1,
            "dormant" => hygiene.dormant_skills += 1,
            "not_seen_in_sample" => hygiene.not_seen_in_sample += 1,
            "unused" => hygiene.unused_skills += 1,
            "review_needed" => hygiene.high_friction_skills += 1,
            _ => {}
        }
    }
    let instruction_candidates = legacy
        .l0_candidates
        .saturating_sub(legacy.dormant_skills + legacy.high_friction_skills);
    hygiene.l0_candidates =
        instruction_candidates + hygiene.dormant_skills + hygiene.high_friction_skills;
    hygiene
}

fn recommendations(
    fleet: &FleetHealth<'_>,
    drift: &Drift<'_>,
    method: &MethodAndSkills<'_>,
    tracing_health: Option<&crate::tracing::TracingHealth>,
    config: Option<&str>,
) -> Vec<Recommendation> {
    use Category::*;
    use Priority::*;

    let mut rows = Vec::new();
    let mut add = |priority, category, title, evidence, suggested_action| {
        rows.push(Recommendation {
            priority,
            category,
            title,
            evidence,
            suggested_action,
        });
    };
    let config_option =
        config.map(|config| format!(" --config {}", crate::process::shell_word(config)));
    let stop_reason = fleet
        .governor
        .stopped
        .then(|| fleet.governor.reasons.first().map(String::as_str))
        .flatten();
    if let Some(row) = local_recommendation(
        fleet.governor.state,
        stop_reason,
        &resource_advice(fleet, config),
    ) {
        add(
            row.priority,
            row.category,
            row.title,
            row.evidence,
            row.suggested_action,
        );
    }
    let mut offline = 0;
    let mut remote_pressure = 0;
    let mut critical = false;
    let mut remote_causes = Vec::new();
    for host in fleet.hosts.iter().filter(|host| host.connection == "ssh") {
        offline += usize::from(host.reachability == "unavailable");
        remote_pressure += usize::from(!host.warnings.is_empty());
        critical |= host
            .warnings
            .iter()
            .any(|warning| warning.severity == State::Red);
        if !host.warnings.is_empty()
            && let Some(attr) = host.swap_attribution
            && !attr.summary.is_empty()
        {
            remote_causes.push(format!("{}: {}", host.id, attr.summary));
        }
    }
    if offline + remote_pressure > 0 {
        let mut evidence = format!(
            "{offline} remote probes unavailable; {remote_pressure} remote hosts report swap or disk warnings"
        );
        if !remote_causes.is_empty() {
            evidence = format!("{evidence}; {}", remote_causes.join("; "));
        }
        add(
            if critical || offline > 0 {
                High
            } else {
                Medium
            },
            FleetHealth,
            "Review remote reachability and storage pressure",
            evidence,
            config_option.as_ref().map_or_else(
                || "Fleet host health review".into(),
                |option| format!("keel plan{option}"),
            ),
        );
    }
    if let Some(health) = tracing_health.filter(|health| !health.healthy) {
        add(
            High,
            FleetHealth,
            "Restore declared tracing service",
            format!("{}: {}", health.primary_host, health.issues.join("; ")),
            format!(
                "keel tracing status{} --json",
                config_option.as_deref().unwrap_or_default()
            ),
        );
    }
    if drift.tools.count > 0 {
        add(
            Medium,
            ToolDrift,
            "Review tool version drift",
            format!(
                "Version differences for {}",
                drift.tools.lagging_tool_names.join(", ")
            ),
            config_option.as_ref().map_or_else(
                || "Component synchronization preview".into(),
                |option| format!("keel component sync{option}"),
            ),
        );
    }
    if !drift.instructions.is_empty() {
        add(
            Medium,
            InstructionDrift,
            "Review drifted harness instructions",
            format!(
                "{} installed projections differ from their method templates",
                drift.instructions.len()
            ),
            "Method repository instruction projection PR".into(),
        );
    }
    if method.review_needed_skill_count > 0 {
        add(
            Medium,
            SkillReview,
            "Review skills with friction or flags",
            format!(
                "{} skills marked review_needed",
                method.review_needed_skill_count
            ),
            "Method repository skill PR for sampled review-needed skills".into(),
        );
    }
    if let Some(kb) = &method.knowledge_base
        && (kb.pending_proposals.count > 0
            || kb.stale_citation_count.is_some_and(|count| count > 0))
    {
        let stale = kb
            .stale_citation_count
            .map_or_else(|| "unavailable".into(), |count| count.to_string());
        add(
            Medium,
            KbCuration,
            "Review knowledge curation queue",
            format!(
                "{} pending proposals; stale uncited records: {stale}",
                kb.pending_proposals.count
            ),
            "Knowledge base proposal and citation review".into(),
        );
    }
    if method.dormant_skill_count > 0 || method.unused_skill_count > 0 {
        let evidence = if method.dormant_skill_count > 0 {
            format!(
                "{} skills marked dormant in sampled telemetry",
                method.dormant_skill_count
            )
        } else {
            format!(
                "{} skills verified unused in sampled telemetry",
                method.unused_skill_count
            )
        };
        add(
            Low,
            SkillRetirement,
            "Review dormant skills for retirement",
            evidence,
            "Method repository skill retirement proposal".into(),
        );
    }
    rows.sort_by_key(|row| row.priority);
    rows
}

fn quota_recommendations(quota: &quota::Summary) -> impl Iterator<Item = Recommendation> + '_ {
    quota
        .providers
        .iter()
        .filter(|provider| !provider.stale)
        .filter_map(|provider| {
            let (priority, title, action) = match provider.status {
                "auth_required" => (
                    Priority::High,
                    "Restore provider authentication",
                    "Operator sign-in review",
                ),
                "low" => (
                    Priority::Medium,
                    "Review provider capacity",
                    "Dispatch capacity review",
                ),
                _ => return None,
            };
            Some(Recommendation {
                priority,
                category: Category::ProviderAuth,
                title,
                evidence: format!("{} reports {}", provider.provider, provider.status),
                suggested_action: format!("{action} for {}", provider.provider),
            })
        })
}

#[cfg(feature = "ui")]
pub(crate) fn add_operator_quota(report: &mut serde_json::Value, quota: &quota::Summary) {
    report["fleet_health"]["quota"] = serde_json::json!(quota);
    if let Some(rows) = report["prioritized_recommendations"].as_array_mut() {
        rows.extend(quota_recommendations(quota).map(|row| serde_json::json!(row)));
        rows.sort_by_key(|row| match row["priority"].as_str() {
            Some("high") => 0,
            Some("medium") => 1,
            _ => 2,
        });
    }
}

fn print(packet: &AdvisorPacket<'_>, out: &mut impl Write) -> Result<()> {
    let fleet = &packet.fleet_health;
    writeln!(out, "Local governor  {}", state_label(fleet.governor.state))?;
    for reason in &fleet.governor.reasons {
        writeln!(out, "  {reason}")?;
    }
    writeln!(
        out,
        "\n{:<20} {:<7} {:<12} {:<12} WARNINGS",
        "HOST", "LINK", "REACHABILITY", "COVERAGE"
    )?;
    for host in &fleet.hosts {
        let warnings = host
            .warnings
            .iter()
            .map(|warning| warning.reason.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        writeln!(
            out,
            "{:<20} {:<7} {:<12} {:<12} {warnings}",
            host.id, host.connection, host.reachability, host.diagnostic_status
        )?;
    }
    writeln!(out, "\nProvider quota  {}", fleet.quota.status)?;
    for provider in &fleet.quota.providers {
        writeln!(out, "  {:<15} {}", provider.provider, provider.status)?;
    }
    let method = &packet.method_and_skills;
    writeln!(
        out,
        "\nDrift  {} tools ({}) | {} instruction files",
        packet.drift.tools.count,
        packet.drift.tools.status,
        packet.drift.instructions.len()
    )?;
    writeln!(
        out,
        "Skills {} active | {} review needed | {} dormant | {} unobserved",
        method.active_skill_count,
        method.review_needed_skill_count,
        method.dormant_skill_count,
        method.unobserved_skill_count
    )?;
    if let Some(kb) = &method.knowledge_base {
        writeln!(
            out,
            "KB     {} decisions | {} lessons | {} pending",
            kb.canonical_decisions, kb.canonical_lessons, kb.pending_proposals.count
        )?;
    }
    if packet.prioritized_recommendations.is_empty() {
        writeln!(out, "\nNo recommendations from sampled evidence.")?;
    } else {
        writeln!(out, "\n{:<9} RECOMMENDATION", "PRIORITY")?;
        for row in &packet.prioritized_recommendations {
            writeln!(
                out,
                "{:<9} {}\n          {}\n          {}",
                row.priority.label(),
                row.title,
                row.evidence,
                row.suggested_action
            )?;
        }
    }
    Ok(())
}

pub fn run(
    options: crate::Options,
    local_only: bool,
    operator_evidence: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let fleet = crate::load(&options)?;
    let fleet = fleet.as_ref();
    let remote_fleet = fleet.filter(|_| !local_only);
    let reports = if local_only {
        let local = crate::local_host(fleet);
        vec![HostReport::diagnostic_with(
            &local,
            probe::diagnostic(local.target, 2),
            crate::memory_coverage,
        )]
    } else {
        crate::diagnostic_reports(remote_fleet, remote_fleet.is_some())
    };
    let quota = operator_evidence.then(|| quota::discover_quota(fleet));
    run_with_reports(options, local_only, fleet, &reports, quota.as_ref(), out)
}

fn run_with_reports(
    options: crate::Options,
    local_only: bool,
    fleet: Option<&Fleet>,
    reports: &[HostReport<probe::System>],
    quota: Option<&quota::Summary>,
    out: &mut impl Write,
) -> Result<ExitCode> {
    run_with_reports_method(options, local_only, !local_only, fleet, reports, quota, out)
}

#[allow(clippy::too_many_arguments)]
fn run_with_reports_method(
    options: crate::Options,
    local_only: bool,
    remote_method: bool,
    fleet: Option<&Fleet>,
    reports: &[HostReport<probe::System>],
    quota: Option<&quota::Summary>,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let local = crate::local_host(fleet);
    let remote_fleet = fleet.filter(|_| !local_only);
    let config = options
        .config
        .as_deref()
        .and_then(Path::to_str)
        .filter(|arg| safe_arg(arg));
    let escaped_config = config
        .filter(|path| path.starts_with('-'))
        .map(|path| format!("./{path}"));
    let config = escaped_config.as_deref().or(config);
    let unavailable = quota::Summary {
        status: "unavailable",
        providers: Vec::new(),
    };
    let fleet_health = fleet_health(fleet, reports, &local, quota.unwrap_or(&unavailable));
    let summary = if remote_method {
        method::discover_method(fleet)
    } else {
        method::discover_method_local(fleet)
    };
    let drift = Drift {
        tools: tool_drift(remote_fleet, reports, config),
        instructions: summary
            .drifted_instructions()
            .map(|(harness, path)| InstructionDrift { harness, path })
            .collect(),
    };
    let kb_supported = fleet
        .is_some_and(|fleet| matches!(fleet.knowledge.adapter, KnowledgeAdapter::GitMarkdownFts));
    let method_and_skills = method_health(&summary, kb_supported);
    let legacy_hygiene = if let Some(fleet) = fleet {
        let mut local_fleet = crate::schema::parse(
            "schema_version: '2'\nrung: 1\nhosts:\n  local:\n    profile: laptop\n    connection: {kind: local}\n",
        )?;
        local_fleet.config_path = fleet.config_path.clone();
        local_fleet.method = fleet.method.clone();
        backpass::hygiene(&local_fleet, None, None)?.0
    } else {
        backpass::HygieneSummary::default()
    };
    let backpass_hygiene = aligned_backpass_hygiene(&summary, &legacy_hygiene);
    let tracing_health = fleet.and_then(|fleet| {
        let tracing = fleet.topology.tracing.as_ref()?;
        if !local_only || tracing.primary_host == local.id {
            crate::tracing::probe_health(fleet)
        } else {
            None
        }
    });
    let mut prioritized_recommendations = recommendations(
        &fleet_health,
        &drift,
        &method_and_skills,
        tracing_health.as_ref(),
        config,
    );
    prioritized_recommendations.extend(quota_recommendations(fleet_health.quota));
    if backpass_hygiene.oversized_instructions > 0 {
        prioritized_recommendations.push(Recommendation {
            priority: Priority::Medium,
            category: Category::BackpassHygiene,
            title: "Trim or cite oversized L0 instructions",
            evidence: format!(
                "{} instruction files exceed the L0 budget",
                backpass_hygiene.oversized_instructions
            ),
            suggested_action: config.map_or_else(
                || "keel backpass hygiene --config <fleet-config>".into(),
                |config| {
                    format!(
                        "keel backpass hygiene --config {}",
                        crate::process::shell_word(config)
                    )
                },
            ),
        });
    }
    prioritized_recommendations.sort_by_key(|row| row.priority);
    let packet = AdvisorPacket {
        resource_advice: resource_advice(&fleet_health, config),
        fleet_health,
        drift,
        method_and_skills,
        backpass_hygiene,
        prioritized_recommendations,
    };
    if options.json {
        crate::json(out, &packet)?;
    } else {
        print(&packet, out)?;
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn build_with_reports(
    fleet: Option<&Fleet>,
    reports: &[HostReport<probe::System>],
) -> Result<serde_json::Value> {
    let mut bytes = Vec::new();
    // Studio advise reuses the shared diagnostic sample and stays provider-free:
    // skip cross-host method telemetry probes to remote peers.
    let _ = run_with_reports_method(
        crate::Options {
            config: fleet.and_then(|fleet| fleet.config_path.clone()),
            json: true,
        },
        false,
        false,
        fleet,
        reports,
        None,
        &mut bytes,
    )?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_advice_matches_cli_evidence_and_actions_across_stop_changes() {
        let metrics = probe::Metrics::default();
        let quota = quota::Summary {
            status: "unavailable",
            providers: vec![],
        };
        let attribution = probe::SwapAttribution {
            cause: "fixture",
            summary: "swap attribution, kept verbatim".into(),
            psi_some_avg10: None,
            memory_free_percent: None,
            shmem_bytes: None,
            tmpfs_tmp_bytes: None,
            process_swap_bytes: None,
            compressor_stored_bytes: None,
            top_processes: vec![],
        };
        let build = |pressure: bool, control: &crate::control::ControlState| {
            let mut raw = governor::evaluate(&metrics, &Resources::default());
            raw.state = if pressure { State::Red } else { State::Green };
            raw.reasons = if pressure {
                vec!["swap diagnostic".into(), "RAM pressure".into()]
            } else {
                vec![]
            };
            let gov = governor::effective_admission(control, raw);
            let mut reasons = gov.reasons;
            if pressure {
                reasons.push("local probe unavailable".into());
            }
            let fleet = FleetHealth {
                governor: Admission {
                    state: gov.state,
                    reasons,
                    stopped: gov.stopped,
                    resource_admission: gov.resource_admission,
                },
                hosts: vec![HostHealth {
                    id: "fixture",
                    connection: "local",
                    reachability: "unavailable",
                    warnings: vec![],
                    swap_attribution: Some(&attribution),
                    diagnostic_status: "unavailable",
                }],
                quota: &quota,
            };
            let resource = resource_advice(&fleet, Some("/fixture/fleet file.yaml"));
            let stop = control
                .blocks_new_dispatch()
                .then(|| fleet.governor.reasons[0].as_str());
            let rows: Vec<_> = local_recommendation(fleet.governor.state, stop, &resource)
                .into_iter()
                .collect();
            serde_json::json!({"fleet_health":fleet, "resource_advice":resource, "prioritized_recommendations":rows})
        };
        for pressure in [false, true] {
            for initially_stopped in [false, true] {
                let initial = crate::control::ControlState {
                    paused: initially_stopped,
                    reason: Some("old reason".into()),
                    ..Default::default()
                };
                let cached = build(pressure, &initial);
                for stopped in [false, true, false] {
                    let control = crate::control::ControlState {
                        paused: stopped,
                        reason: Some("maintenance".into()),
                        ..Default::default()
                    };
                    let cli = build(pressure, &control);
                    let mut served = cached.clone();
                    refresh_control(&mut served, &control);
                    assert_eq!(
                        served["prioritized_recommendations"],
                        cli["prioritized_recommendations"]
                    );
                    assert_eq!(served["resource_advice"], cached["resource_advice"]);
                    let evidence = if pressure {
                        "swap diagnostic; RAM pressure; local probe unavailable; swap attribution, kept verbatim"
                    } else {
                        ""
                    };
                    assert_eq!(served["resource_advice"]["evidence"], evidence);
                    if stopped {
                        let expected = if pressure {
                            format!("emergency stop: maintenance; {evidence}")
                        } else {
                            "emergency stop: maintenance".into()
                        };
                        assert_eq!(
                            served["prioritized_recommendations"][0]["evidence"],
                            expected
                        );
                        assert_eq!(
                            served["prioritized_recommendations"][0]["suggested_action"],
                            crate::control::RESUME_HINT
                        );
                    } else if pressure {
                        let action = served["prioritized_recommendations"][0]["suggested_action"]
                            .as_str()
                            .unwrap();
                        assert!(action.contains(" --config "));
                        assert!(action.contains("/fixture/fleet file.yaml"));
                    }
                }
            }
        }
    }
}
