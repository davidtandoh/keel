//! `keel context-hub` commands. Validation and preview never write.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use serde_json::json;

use super::store::{self, DeliveryRequest, LifecycleAction, PlanRequest};
use super::{ContextHealth, GitReader, Role, ValidateOptions, discovery, validate_with};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Validate one checkout's committed context-hub.yaml offline.
    Validate {
        path: PathBuf,
        /// Ref to inspect. Resolved to a commit from local objects only.
        #[arg(long = "ref")]
        reference: Option<String>,
        /// Directory whose child checkouts may confirm member backlinks.
        #[arg(long)]
        scope: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Preview hubs, members and hints in one directory. Read-only.
    Preview {
        scope: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Show tracked hubs, checkout links and pending plans.
    State {
        #[arg(long)]
        json: bool,
    },
    /// Plan tracking for a hub and a selected subset of its members.
    Plan {
        #[arg(long)]
        hub: PathBuf,
        #[arg(long = "ref")]
        reference: Option<String>,
        /// Declared member repository URL to approve. Repeat for each.
        #[arg(long = "member")]
        members: Vec<String>,
        /// Entry-point role to include. Defaults to every declared role.
        #[arg(long = "role", value_enum)]
        roles: Vec<Role>,
        #[arg(long)]
        scope: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Confirm a plan once with its token.
    Confirm {
        token: String,
        #[arg(long)]
        json: bool,
    },
    /// Discard a plan. Writes no grant.
    Cancel {
        token: String,
        #[arg(long)]
        json: bool,
    },
    /// Link a checkout whose origin is an SSH alias to one canonical repository.
    LinkCheckout {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        checkout: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Pause, resume, untrack, refresh or report access loss for a tracked project.
    Lifecycle {
        project_id: String,
        #[arg(value_enum)]
        action: LifecycleAction,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        scope: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Resolve one approved document at the approved revision for an agent.
    Resolve {
        #[arg(long)]
        project: String,
        #[arg(long)]
        path: String,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Validate { json, .. }
            | Self::Preview { json, .. }
            | Self::State { json }
            | Self::Plan { json, .. }
            | Self::Confirm { json, .. }
            | Self::Cancel { json, .. }
            | Self::LinkCheckout { json, .. }
            | Self::Lifecycle { json, .. }
            | Self::Resolve { json, .. } => *json,
        }
    }

    pub fn run(self, state: &Path, out: &mut impl Write) -> Result<ExitCode> {
        let json = self.json_requested();
        match self {
            Self::Validate {
                path,
                reference,
                scope,
                ..
            } => {
                let path = super::local_path(&path)?;
                let mut git = GitReader::default();
                let checkouts = match scope {
                    Some(scope) => discovery::scan_checkouts(
                        &mut git,
                        &super::local_path(&scope)?,
                        &store::load(state)?.checkout_links,
                    )?,
                    None => Vec::new(),
                };
                let report = validate_with(
                    &mut git,
                    &path,
                    ValidateOptions {
                        reference: reference.as_deref(),
                        checkouts: &checkouts,
                    },
                );
                let failed = matches!(
                    report.context_health,
                    ContextHealth::Broken | ContextHealth::Unreachable
                );
                if json {
                    crate::json(out, &report)?;
                } else {
                    writeln!(
                        out,
                        "context health: {}; manifest: {}; revision: {}",
                        label(&report.context_health),
                        label(&report.manifest),
                        report.revision.as_deref().unwrap_or("unknown")
                    )?;
                    for found in &report.issues {
                        writeln!(out, "  {} {}: {}", found.code, found.field, found.message)?;
                    }
                    for member in &report.members {
                        writeln!(
                            out,
                            "  member {}: backlink {}",
                            member.repo,
                            label(&member.backlink)
                        )?;
                    }
                }
                Ok(if failed {
                    ExitCode::FAILURE
                } else {
                    ExitCode::SUCCESS
                })
            }
            Self::Preview { scope, .. } => {
                let preview = discovery::preview(state, &scope)?;
                if json {
                    crate::json(out, &preview)?;
                } else {
                    writeln!(
                        out,
                        "read-only preview of {}: no fetch, clone or indexing",
                        preview.scope
                    )?;
                    writeln!(
                        out,
                        "tracked hubs: {}; candidates: {}; member pointers: {}; not declared: {}",
                        preview.tracked_hubs.len(),
                        preview.candidates.len(),
                        preview.member_pointers.len(),
                        preview.not_declared.len()
                    )?;
                    for candidate in &preview.candidates {
                        writeln!(
                            out,
                            "  candidate {} ({}) {}: {} proposed members",
                            candidate.report.name.as_deref().unwrap_or("unnamed"),
                            candidate.report.path,
                            label(&candidate.report.context_health),
                            candidate.report.members.len()
                        )?;
                    }
                }
                Ok(ExitCode::SUCCESS)
            }
            Self::State { .. } => emit(out, &store::snapshot(state)?),
            Self::Plan {
                hub,
                reference,
                members,
                roles,
                scope,
                ..
            } => {
                let planned = store::plan_tracking(
                    state,
                    PlanRequest {
                        owner: store::local_operator(),
                        hub_checkout: hub,
                        reference,
                        members,
                        roles: (!roles.is_empty()).then_some(roles),
                        scope,
                    },
                )?;
                emit(out, &json!(planned))
            }
            Self::Confirm { token, .. } => emit(
                out,
                &json!(store::confirm_tracking(
                    state,
                    &token,
                    &store::local_operator()
                )?),
            ),
            Self::Cancel { token, .. } => emit(out, &store::cancel_plan(state, &token)?),
            Self::LinkCheckout { repo, checkout, .. } => {
                emit(out, &store::link_checkout(state, &repo, &checkout)?)
            }
            Self::Lifecycle {
                project_id,
                action,
                reason,
                repo,
                scope,
                ..
            } => emit(
                out,
                &store::lifecycle(
                    state,
                    &project_id,
                    action,
                    reason.as_deref(),
                    repo.as_deref(),
                    scope.as_deref(),
                )?,
            ),
            Self::Resolve {
                project,
                path,
                repo,
                ..
            } => {
                let delivery = store::resolve_agent_context(
                    state,
                    &DeliveryRequest {
                        project_id: project,
                        repo,
                        path,
                    },
                )?;
                let delivered = delivery.receipt.outcome == "delivered";
                if json {
                    crate::json(out, &delivery)?;
                } else if let Some(content) = &delivery.content {
                    out.write_all(content.as_bytes())?;
                } else {
                    writeln!(
                        out,
                        "denied: {}",
                        delivery.receipt.reason.unwrap_or("unknown")
                    )?;
                }
                Ok(if delivered {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                })
            }
        }
    }
}

fn emit(out: &mut impl Write, value: &serde_json::Value) -> Result<ExitCode> {
    crate::json_value(out, value)?;
    Ok(ExitCode::SUCCESS)
}

/// The snake_case contract name shown in JSON, for human output.
fn label(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

// ------------------------------------------------------------------ Spec 56 CLI handlers

pub fn run_snapshot(
    state: &Path,
    project: &str,
    json_out: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    match super::retrieval::snapshot_for_project(state, project)? {
        Ok(pin) => {
            if json_out {
                crate::json(out, &pin)?;
            } else {
                writeln!(
                    out,
                    "version={} project={} revision={} snapshot={}",
                    pin.version, pin.project_id, pin.revision, pin.snapshot_id
                )?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(failure) => {
            if json_out {
                crate::json(
                    out,
                    &json!({"outcome": failure.outcome, "reason": failure.reason}),
                )?;
            } else {
                writeln!(out, "{}: {}", failure.outcome, failure.reason)?;
            }
            Ok(ExitCode::FAILURE)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_resolve(
    state: &Path,
    query: &Path,
    pin: Option<&Path>,
    repo: Option<&Path>,
    session: Option<String>,
    turn: Option<String>,
    harness: Option<String>,
    observed_slice: Option<&Path>,
    json_out: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let query_json = super::retrieval::read_query_file(query)?;
    let explicit_pin = match pin {
        Some(path) => Some(super::retrieval::read_pin_file(path)?),
        None => None,
    };
    let observed = match observed_slice {
        Some(path) => Some(super::retrieval::read_observed_slice(path)?),
        None => None,
    };
    let repo_for_pin = repo
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    let output = super::retrieval::resolve(
        state,
        &super::retrieval::ResolveOptions {
            query_json,
            explicit_pin,
            repo_for_pin,
            session,
            turn,
            harness,
            observed_slice: observed,
            write_receipt: true,
        },
    )?;
    let delivered = output.receipt.observation.outcome == "delivered";
    if json_out {
        crate::json(out, &output)?;
    } else if let Some(slice) = &output.slice {
        out.write_all(slice.as_bytes())?;
    } else {
        writeln!(
            out,
            "{}: {}",
            output.receipt.observation.outcome,
            output
                .receipt
                .observation
                .reason
                .as_deref()
                .unwrap_or("unknown")
        )?;
    }
    Ok(if delivered {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

pub fn run_verify(
    state: &Path,
    receipt_path: &Path,
    observed_slice: Option<&Path>,
    json_out: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let receipt = super::retrieval::load_receipt(receipt_path)?;
    let observed = match observed_slice {
        Some(path) => Some(super::retrieval::read_observed_slice(path)?),
        None => None,
    };
    let report = super::retrieval::verify_receipt(state, &receipt, observed.as_deref())?;
    if json_out {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "verify: {}{} (injection={})",
            report.status,
            report
                .reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default(),
            report.injection_status
        )?;
    }
    Ok(if report.status == "match" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

pub fn run_diff(
    left_path: &Path,
    right_path: &Path,
    json_out: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let left = super::retrieval::load_receipt(left_path)?;
    let right = super::retrieval::load_receipt(right_path)?;
    let report = super::retrieval::diff_receipts(&left, &right);
    if json_out {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "first_difference: {} (changed_documents={}, changed_chunks={})",
            report.first_difference,
            report.changed_documents.len(),
            report.changed_chunks.len()
        )?;
    }
    Ok(if report.determinism_fault {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

pub fn run_status(
    state: &Path,
    project: Option<&str>,
    json_out: bool,
    out: &mut impl Write,
) -> Result<ExitCode> {
    let report = super::retrieval::local_status(state, project)?;
    if json_out {
        crate::json(out, &report)?;
    } else {
        writeln!(
            out,
            "projects: {} (machines: {})",
            report.projects.len(),
            report.machines
        )?;
        for proj in &report.projects {
            writeln!(
                out,
                "  project {} split={} pins={}",
                proj.project_id,
                proj.split,
                proj.pins.len()
            )?;
            for pin in &proj.pins {
                writeln!(
                    out,
                    "    {} {} freshness={} sessions={}",
                    &pin.revision[..12.min(pin.revision.len())],
                    &pin.snapshot_id[..12.min(pin.snapshot_id.len())],
                    pin.freshness.status,
                    pin.sessions.join(",")
                )?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
