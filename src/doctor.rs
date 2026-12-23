use keel::harnesses::{self, HARNESSES};
use serde::Serialize;

use crate::governor;
use crate::inspect::{self, MISSING_MARKER};
use crate::probe;
use crate::process::{Target, shell_word};
use crate::schema::{Capability, Fleet, GIB, Host, Resources};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Serialize)]
pub struct Check {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub governor: Option<serde_json::Value>,
    pub id: &'static str,
    pub outcome: Outcome,
    pub detail: String,
    pub fix_hint: Option<String>,
}

// Bound the whole check, including SSH, identity commands and non-interactive sudo.
const ISOLATION_SECONDS: u64 = 3;
// A PATH lookup needs one shell start, so reuse the isolation check's budget.
const ADAPTER_SECONDS: u64 = ISOLATION_SECONDS;
const ADAPTER_SCRIPT: &str = r#"
PATH="$PATH:${HOME:-}/.local/bin:${HOME:-}/.cargo/bin:/opt/homebrew/bin:/usr/local/bin"
command -v "$1" >/dev/null
"#;
const ISOLATION_SCRIPT: &str = r#"
uid=$(id -u) || exit 1
case "$uid" in
  0) printf '%s\n' root; exit 0 ;;
  ''|*[!0-9]*) exit 1 ;;
esac
user=$(id -un) && groups=$(id -Gn) || exit 1
[ -n "$user" ] || exit 1
case " $groups " in
  *" admin "*|*" sudo "*|*" wheel "*) printf '%s\n' personal_admin; exit 0 ;;
esac
if sudo -n true >/dev/null 2>&1; then
  printf '%s\n' personal_admin
else
  printf '%s\n' dedicated_unprivileged
fi
"#;

#[derive(Serialize)]
pub(crate) struct IsolationReport<'a> {
    pub host: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    pub isolation_posture: &'static str,
    pub remediation: &'static str,
}

impl IsolationReport<'_> {
    pub(crate) fn check(&self) -> Check {
        Check {
            governor: None,
            id: "isolation_posture",
            outcome: if self.isolation_posture == "dedicated_unprivileged" {
                Outcome::Pass
            } else {
                Outcome::Warn
            },
            detail: self.isolation_posture.into(),
            fix_hint: Some(self.remediation.into()),
        }
    }
}

pub(crate) fn isolation_reports(fleet: Option<&Fleet>) -> Vec<IsolationReport<'_>> {
    std::thread::scope(|scope| {
        #[expect(
            clippy::needless_collect,
            reason = "start independent host probes before waiting for any of them"
        )]
        let probes: Vec<_> = crate::hosts(fleet)
            .map(|host| {
                let id = host.id;
                (id, scope.spawn(move || probe_isolation(id, host.target)))
            })
            .collect();
        probes
            .into_iter()
            .map(|(id, probe)| probe.join().unwrap_or_else(|_| unavailable(id)))
            .collect()
    })
}

fn unavailable(host: &str) -> IsolationReport<'_> {
    isolation_report(host, None, None)
}

fn probe_isolation<'a>(host: &'a str, target: Target<'_>) -> IsolationReport<'a> {
    isolation_report(host, isolation_posture(target).ok(), None)
}

pub(crate) fn isolation_posture(target: Target<'_>) -> anyhow::Result<&'static str> {
    let output = target.shell(ISOLATION_SCRIPT, &[], ISOLATION_SECONDS)?;
    match output.as_slice() {
        b"dedicated_unprivileged\n" => Ok("dedicated_unprivileged"),
        b"personal_admin\n" => Ok("personal_admin"),
        b"root\n" => Ok("root"),
        _ => anyhow::bail!("unexpected isolation posture"),
    }
}

pub(crate) fn isolation_report<'a>(
    host: &'a str,
    posture: Option<&'static str>,
    status: Option<&'static str>,
) -> IsolationReport<'a> {
    let isolation_posture = posture.unwrap_or("unavailable");
    let remediation = match isolation_posture {
        "dedicated_unprivileged" => {
            "Keep the worker account outside administrator groups and passwordless sudo."
        }
        "personal_admin" => {
            "Run workers under a dedicated account without administrator groups or passwordless sudo."
        }
        "root" => {
            "Run workers under a dedicated non-root account without administrator privileges."
        }
        _ => "Check host reachability and the identity commands, then rerun doctor.",
    };
    IsolationReport {
        host,
        status,
        isolation_posture,
        remediation,
    }
}

impl Check {
    pub fn pass(id: &'static str, detail: impl Into<String>) -> Self {
        Self {
            governor: None,
            id,
            outcome: Outcome::Pass,
            detail: detail.into(),
            fix_hint: None,
        }
    }

    pub fn issue(
        id: &'static str,
        outcome: Outcome,
        detail: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            governor: None,
            id,
            outcome,
            detail: detail.into(),
            fix_hint: Some(hint.into()),
        }
    }
}

pub fn check(
    target: Target<'_>,
    fleet: Option<&Fleet>,
    host: Option<&Host>,
    host_id: &str,
    resources: &Resources,
) -> Vec<Check> {
    let mut checks = Vec::new();
    for schedule in fleet
        .into_iter()
        .flat_map(|fleet| &fleet.schedules)
        .filter(|schedule| !schedule.kind.implemented())
    {
        checks.push(Check::issue(
            "schedule_provider",
            Outcome::Warn,
            format!(
                "Schedule {} kind {:?} is unimplemented and skipped",
                schedule.id, schedule.kind
            ),
            "Remove the schedule or select an implemented kind.",
        ));
    }
    let system = match probe::status_with_budget(target, None, 12, true) {
        Ok(system) => system,
        Err(error) => {
            checks.push(Check::issue(
                "host_probe",
                Outcome::Fail,
                format!("{error:#}"),
                "Retry `keel status --json` after checking the local shell and probe commands.",
            ));
            return checks;
        }
    };
    let Some(tools) = &system.tools else {
        return checks;
    };
    let present = |name: &str| tools.get(name).is_some_and(|tool| tool.present);
    let capability = |capability| host.is_some_and(|host| host.capabilities.contains(&capability));

    for (tool, needed, fix) in [
        ("git", true, "Install Git and verify `git --version`."),
        (
            "ssh",
            fleet.is_some_and(|fleet| {
                fleet
                    .hosts
                    .values()
                    .any(|host| matches!(host.connection, crate::schema::Connection::Ssh { .. }))
            }),
            "Install the OpenSSH client and verify `ssh -V`.",
        ),
        ("gh", false, "Install GitHub CLI and verify `gh --version`."),
    ] {
        if needed {
            checks.push(if present(tool) {
                Check::pass(tool, "available on PATH")
            } else {
                Check::issue(
                    tool,
                    Outcome::Fail,
                    "required CLI is missing from PATH",
                    fix,
                )
            });
        }
    }

    if capability(Capability::Coordinator) {
        checks.push(
            if host.is_some_and(|host| {
                host.coordinator_checkout.is_some()
                    || matches!(host.connection, crate::schema::Connection::Local {})
                        && crate::coordinators::env_checkout().is_some()
            }) {
                Check::pass("coordinator", "coordinator checkout is configured")
            } else {
                Check::issue(
                    "coordinator",
                    Outcome::Warn,
                    "no coordinator checkout is configured",
                    format!("Set hosts.{host_id}.coordinator_checkout in fleet.yaml."),
                )
            },
        );
    }
    // Only a declared adapter names a control-plane CLI that Keel can check.
    if capability(Capability::ControlPlane)
        && let Some(adapter) = fleet
            .and_then(|fleet| fleet.topology.control_plane.as_ref())
            .and_then(|control| control.adapter.as_deref())
    {
        checks.push(
            if present(adapter)
                || target
                    .shell(ADAPTER_SCRIPT, &[adapter], ADAPTER_SECONDS)
                    .is_ok()
            {
                Check::pass(
                    "control_plane",
                    format!("adapter {adapter} is available on PATH"),
                )
            } else {
                Check::issue(
                    "control_plane",
                    Outcome::Fail,
                    format!("control-plane adapter {adapter} is missing from PATH"),
                    format!("Install the pinned build and verify `{adapter} --version`."),
                )
            },
        );
    }

    // A capability that names a probed tool declares that tool as required.
    for declared in host.into_iter().flat_map(|host| &host.capabilities) {
        let id = serde_json::to_value(declared).unwrap_or_default();
        let Some(tool) = probe::TOOLS.iter().copied().find(|tool| id == *tool) else {
            continue;
        };
        checks.push(if present(tool) {
            Check::pass(tool, "available on PATH")
        } else {
            Check::issue(
                tool,
                Outcome::Fail,
                "tool declared in host capabilities is missing from PATH",
                format!("Install `{tool}` and verify it on PATH, or remove `{tool}` from this host's capabilities."),
            )
        });
    }

    checks.push(agent_cli(present));

    let tailscale_required = capability(Capability::TailnetServe)
        || fleet.is_some_and(|fleet| {
            fleet
                .previews
                .as_ref()
                .is_some_and(|previews| previews.enabled)
                || fleet
                    .topology
                    .control_plane
                    .as_ref()
                    .is_some_and(|control| {
                        host.is_some()
                            && control.host == host_id
                            && control.exposure == crate::schema::Exposure::TailscaleServe
                    })
        });
    let tailscale = system.tailscale.as_deref().unwrap_or("unavailable");
    checks.push(match tailscale {
        "Running" => Check::pass("tailscale", "backend is running"),
        state => Check::issue(
            "tailscale",
            if tailscale_required {
                Outcome::Fail
            } else {
                Outcome::Warn
            },
            format!("backend: {state}"),
            if state == "missing" {
                "Install Tailscale if this host needs a tailnet, then verify `tailscale status`."
            } else {
                "Run `tailscale status` and connect the client if this host needs a tailnet."
            },
        ),
    });

    let known_disk = system.metrics.free_disk_bytes;
    let disk_fix = format!(
        "Run `keel inspect --json` and free space until `df -Pk ~` shows at least {} GiB available.",
        resources.min_free_disk_gb
    );
    checks.push(match known_disk {
        Some(bytes) if bytes >= u64::from(resources.min_free_disk_gb) * GIB => Check::pass(
            "free_disk",
            format!("{:.2} GiB available", bytes as f64 / GIB as f64),
        ),
        Some(bytes) => Check::issue(
            "free_disk",
            if bytes < resources.critical_disk_bytes() {
                Outcome::Fail
            } else {
                Outcome::Warn
            },
            format!(
                "{:.2} GiB available, below {} GiB target",
                bytes as f64 / GIB as f64,
                resources.min_free_disk_gb
            ),
            disk_fix,
        ),
        None => Check::issue(
            "free_disk",
            Outcome::Fail,
            "disk headroom could not be measured",
            "Run `df -Pk ~` and check that the home filesystem is readable.",
        ),
    });

    let swap = system.metrics.swap_used_bytes;
    let active_pressure = system.metrics.active_memory_pressure == Some(true);
    let tmpfs_bloat = system
        .metrics
        .swap_attribution
        .as_ref()
        .is_some_and(|entry| entry.cause == "tmpfs_bloat");
    let partition_percent = swap
        .zip(system.metrics.swap_total_bytes)
        .filter(|(used, total)| *total > 0 && *used <= *total)
        .map(|(used, total)| (u128::from(used) * 100 / u128::from(total)) as u64);
    let explicit_ceiling_breach = resources.cold_swap_ceiling_mb.is_some_and(|ceiling_mb| {
        swap.is_some_and(|bytes| bytes > u64::from(ceiling_mb) * crate::schema::MIB)
    });
    checks.push(match swap {
        Some(bytes) if partition_percent.is_some_and(|pct| pct >= 85) => {
            let pct = partition_percent.unwrap_or_default();
            Check::issue(
                "swap",
                Outcome::Warn,
                format!(
                    "{:.2} GiB swap used ({pct}% of swap partition; advisory only)",
                    bytes as f64 / GIB as f64
                ),
                if crate::governor::evaluate(&system.metrics, resources).idle_swap_candidate {
                    "No memory pressure or swap I/O observed. Swap does not hold background jobs. Safe cleanup may not reduce swap."
                } else {
                    "Review swap holders and native memory pressure before taking action."
                },
            )
        }
        Some(bytes) if explicit_ceiling_breach => Check::issue(
            "swap",
            Outcome::Warn,
            format!(
                "{:.2} GiB cold swap exceeds advisory {} MiB ceiling",
                bytes as f64 / GIB as f64,
                resources.cold_swap_ceiling_mb.unwrap_or(0)
            ),
            "Adjust `cold_swap_ceiling_mb` in `fleet.yaml` or close cold processes.",
        ),
        Some(bytes)
            if system.metrics.active_memory_pressure == Some(false)
                && !active_pressure
                && !tmpfs_bloat =>
        {
            Check::pass(
                "swap",
                format!("{:.2} GiB cold swap (no active pressure)", bytes as f64 / GIB as f64),
            )
        }
        Some(bytes) if !active_pressure && !tmpfs_bloat && bytes <= u64::from(resources.max_swap_mb) * crate::schema::MIB => {
            Check::pass("swap", format!("{:.2} GiB used", bytes as f64 / GIB as f64))
        }
        Some(bytes) => {
            let mut detail = format!(
                "{:.2} GiB used, above the {} MiB advisory threshold",
                bytes as f64 / GIB as f64,
                resources.max_swap_mb
            );
            let mut fix = "Reduce concurrent workers or close memory-heavy processes. Recheck with `keel governor status --json`.".to_owned();
            if let Some(attribution) = &system.metrics.swap_attribution {
                if !attribution.summary.is_empty() {
                    detail = format!("{detail} ({})", attribution.summary);
                }
                if attribution.cause == "tmpfs_bloat" {
                    fix = "Run `keel inspect --json` to review large tmpfs directories. Confirm ownership and activity separately.".to_owned();
                } else if let Some(holder) = attribution.top_processes.first() {
                    fix = format!(
                        "Review sampled holder `{}` (PID {}, {:.2} GiB), then recheck `keel governor status --json`.",
                        holder.command,
                        holder.pid,
                        holder.bytes as f64 / GIB as f64
                    );
                }
            }
            Check::issue(
                "swap",
                Outcome::Warn,
                detail,
                fix,
            )
        }
        None => Check::issue("swap", Outcome::Warn, "swap usage could not be measured", "Run `sysctl -n vm.swapusage` on macOS or inspect `/proc/meminfo` on Linux."),
    });
    if active_pressure {
        let summary = system
            .metrics
            .swap_attribution
            .as_ref()
            .map(|entry| entry.summary.as_str())
            .filter(|summary| !summary.is_empty())
            .unwrap_or("OS reported active memory pressure");
        checks.push(Check::issue(
            "memory_pressure",
            Outcome::Warn,
            summary,
            "Recheck memory pressure before starting more work.",
        ));
    }
    let governor = governor::effective_admission(
        &crate::control::admission_state(),
        governor::evaluate(&system.metrics, resources),
    );
    let outcome = match governor.state {
        governor::State::Green => Outcome::Pass,
        governor::State::Yellow | governor::State::Red => Outcome::Warn,
    };
    let mut governor_check = if outcome == Outcome::Pass {
        Check::pass("governor", "GREEN")
    } else {
        Check::issue(
            "governor",
            outcome,
            format!("{:?}: {}", governor.state, governor.reasons.join(", ")),
            "Run `keel governor status --json` to check worker admission.",
        )
    };
    governor_check.governor = Some(serde_json::json!(governor));
    checks.push(governor_check);

    if system.os == "Darwin" && resources.spotlight_exclude_managed_dirs {
        checks.extend(check_spotlight(target));
    }
    checks
}

fn agent_cli(present: impl Fn(&str) -> bool) -> Check {
    let found: Vec<_> = harnesses::cli_names()
        .filter(|tool| present(tool))
        .collect();
    if found.is_empty() {
        let labels: Vec<_> = HARNESSES.iter().map(|harness| harness.label).collect();
        Check::issue(
            "agent_cli",
            Outcome::Warn,
            "no supported agent CLI was found",
            format!(
                "Install one of {} and verify its version on PATH.",
                labels.join(", ")
            ),
        )
    } else {
        Check::pass("agent_cli", found.join(", "))
    }
}

fn check_spotlight(target: Target<'_>) -> Vec<Check> {
    match inspect::spotlight(target) {
        Ok(findings) if findings.is_empty() => vec![Check::pass("spotlight", "all present managed directories have exclusion markers")],
        Ok(findings) => findings.into_iter().filter(|finding| finding.kind == MISSING_MARKER).map(|finding| {
            let marker = format!("{}/.metadata_never_index", finding.path);
            let quoted = shell_word(&marker);
            Check::issue(
                "spotlight", Outcome::Warn,
                format!("{marker} is missing or not a regular file"),
                format!("Check with `ls -ld -- {quoted}`. If the marker is absent, run `touch -- {quoted}`. If it is a symlink, inspect it before replacing it with a regular marker."),
            )
        }).collect(),
        Err(error) => vec![Check::issue("spotlight", Outcome::Warn, format!("{error:#}"), "Check the managed directories are readable and rerun `keel inspect --json`.")],
    }
}

pub fn tailnet_listeners(target: Target<'_>, tracing_port: u16) -> Check {
    const ID: &str = "tailnet_listeners";
    match probe::local_exposed_listeners(target, &[tracing_port, 7420]) {
        Ok(exposed) if exposed.is_empty() => {
            Check::pass(ID, "No managed TCP listeners bind publicly")
        }
        Ok(exposed) => Check::issue(
            ID,
            Outcome::Warn,
            format!(
                "Check which service listens outside loopback or Tailscale on {}",
                exposed.join(", ")
            ),
            "Bind strictly to loopback + tailscale serve or Tailscale IP",
        ),
        Err(error) => Check::issue(
            ID,
            Outcome::Warn,
            format!("TCP listener inventory unavailable: {error:#}"),
            "Check that lsof (macOS) or ss (Linux) can read local TCP listeners.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_cli_check_uses_the_harness_registry() {
        for cli in harnesses::cli_names() {
            // Doctor reads the probe inventory, so an unlisted CLI looks missing.
            assert!(probe::TOOLS.contains(&cli), "{cli}");
            let check = agent_cli(|name| name == cli);
            assert_eq!(check.outcome, Outcome::Pass);
            assert_eq!(check.detail, cli);
        }
        assert_eq!(agent_cli(|_| true).detail, "claude, codex, agy, kiro-cli");
        let missing = agent_cli(|name| name == "omnigent");
        assert_eq!(missing.outcome, Outcome::Warn);
        let hint = missing.fix_hint.unwrap_or_default();
        for harness in HARNESSES {
            assert!(hint.contains(harness.label), "{hint}");
        }
    }
}
