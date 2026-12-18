use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde::Serialize;
use serde_json::Value;

use crate::process::Target;
use crate::schema::{self, Capability, Connection, Fleet, GIB, Host, Profile};

// Read-only checks should complete within a single SSH session. Apply allows
// two hours for cold builds, service drain and health checks.
const PREFLIGHT_SECONDS: u64 = 30;
const APPLY_SECONDS: u64 = 7200;
const WORKER_WRAPPER: &str = "/usr/local/sbin/fleet-upgrade-omnigent";
const DEFAULT_CHECKOUT: &str = "~/workspace/firstmate";

#[derive(Args)]
pub struct Options {
    component: Component,
    #[arg(long)]
    config: PathBuf,
    #[arg(long = "ref", value_name = "SHA")]
    sha: String,
    /// Apply the upgrade after all hosts pass preflight.
    #[arg(long)]
    apply: bool,
    /// Emit a single machine-readable receipt.
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Component {
    Firstmate,
    Omnigent,
}

impl Component {
    pub fn capability(self) -> Capability {
        match self {
            Self::Firstmate => Capability::Firstmate,
            Self::Omnigent => Capability::Omnigent,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    DryRun,
    Apply,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ready,
    PreflightFailed,
    ApplyFailed,
    Upgraded,
}

#[derive(Serialize)]
struct UpgradeReceipt<'a> {
    component: Component,
    target_sha: &'a str,
    mode: Mode,
    status: Status,
    hosts: Vec<HostStep<'a>>,
}

#[derive(Serialize)]
struct HostStep<'a> {
    id: &'a str,
    preflight: &'static str,
    old_sha: Option<String>,
    new_sha: Option<String>,
    status: &'static str,
    detail: String,
}

impl<'a> HostStep<'a> {
    fn new(id: &'a str) -> Self {
        Self {
            id,
            preflight: "pending",
            old_sha: None,
            new_sha: None,
            status: "skipped",
            detail: "apply not started".into(),
        }
    }
}

#[derive(Clone, Copy)]
enum Action<'a> {
    Firstmate(&'a str),
    Station,
    LinuxWorker,
}

pub fn valid_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn ordered_hosts(fleet: &Fleet, component: Component) -> Vec<(&str, &Host)> {
    let control = fleet.topology.control_plane.as_ref();
    let mut hosts: Vec<_> = fleet
        .hosts
        .iter()
        .filter(|(_, host)| host.capabilities.contains(&component.capability()))
        .map(|(id, host)| (id.as_str(), host))
        .collect();
    // Stable sort preserves the manifest's BTreeMap order within each tier.
    hosts.sort_by_key(|(id, host)| {
        if control.is_some_and(|control| control.omnigent_host == *id) {
            return 0;
        }
        match host.profile {
            Profile::Station => 1,
            Profile::LinuxWorker => 2,
            Profile::Laptop => 3,
        }
    });
    hosts
}

fn target(host: &Host) -> Target<'_> {
    match &host.connection {
        Connection::Local {} => Target::local(),
        Connection::Ssh { identity } => Target::ssh(identity),
    }
}

fn preflight<'a>(
    target: Target<'_>,
    host: &'a Host,
    component: Component,
    sha: &str,
) -> Result<(Action<'a>, Option<String>)> {
    let system = crate::probe::system(target, false).context("host_probe_failed")?;
    let free = system
        .metrics
        .free_disk_bytes
        .context("disk_probe_missing")?;
    let required = u64::from(host.resources.min_free_disk_gb) * GIB;
    ensure!(
        free >= required,
        "insufficient_disk: {free} bytes free, {required} required"
    );
    let action = match (component, host.profile, system.os.as_str()) {
        (Component::Firstmate, _, _) => Action::Firstmate(
            host.coordinator_checkout
                .as_deref()
                .unwrap_or(DEFAULT_CHECKOUT),
        ),
        (Component::Omnigent, Profile::Station | Profile::Laptop, "Darwin") => Action::Station,
        (Component::Omnigent, Profile::LinuxWorker, "Linux") => Action::LinuxWorker,
        (Component::Omnigent, profile, os) => {
            bail!("unsupported_omnigent_host: {profile:?} on {os}")
        }
    };
    let old_sha = match action {
        Action::Firstmate(checkout) => Some(git(target, checkout, sha, None)?),
        Action::Station => {
            let (status, bytes) = target.shell_status(STATION_PREFLIGHT, &[], PREFLIGHT_SECONDS)?;
            match status.code() {
                Some(0) => (),
                Some(10) => bail!("agent_kit_missing"),
                _ => {
                    let receipt = parse_json(&bytes).unwrap_or(Value::Null);
                    let reason = receipt["reason"].as_str().unwrap_or("no reason reported");
                    bail!("agent_kit_dry_run_failed: {reason} ({status})");
                }
            }
            // Older managed installs may lack a full commit in the CLI report.
            target
                .shell(STATION_CURRENT, &[], PREFLIGHT_SECONDS)
                .ok()
                .and_then(|bytes| parse_json(&bytes).ok())
                .and_then(|receipt| {
                    (receipt["status"] == "current")
                        .then(|| sha_field(&receipt["first"], "commit"))
                        .flatten()
                })
        }
        Action::LinuxWorker => {
            let (status, bytes) =
                target.shell_status(WORKER_PREFLIGHT, &[WORKER_WRAPPER, sha], PREFLIGHT_SECONDS)?;
            match status.code() {
                Some(0) => std::str::from_utf8(&bytes)
                    .ok()
                    .map(str::trim_end)
                    .filter(|sha| valid_sha(sha))
                    .map(str::to_owned),
                Some(10) => bail!("sudo_wrapper_missing"),
                Some(11) => bail!("sudo_wrapper_not_permitted"),
                _ => bail!("worker_preflight_failed: {status}"),
            }
        }
    };
    Ok((action, old_sha))
}

fn git(target: Target<'_>, checkout: &str, sha: &str, old_sha: Option<&str>) -> Result<String> {
    let seconds = if old_sha.is_some() {
        APPLY_SECONDS
    } else {
        PREFLIGHT_SECONDS
    };
    let (status, bytes) =
        target.shell_status(FIRSTMATE, &[checkout, sha, old_sha.unwrap_or("")], seconds)?;
    let output = std::str::from_utf8(&bytes)?.trim_end();
    ensure!(status.success(), "{output} ({checkout})");
    ensure!(valid_sha(output), "firstmate_head_invalid ({checkout})");
    Ok(output.to_owned())
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    let receipt: Value = serde_json::from_slice(bytes).context("invalid component receipt")?;
    ensure!(
        receipt.is_object(),
        "component receipt must be a JSON object"
    );
    Ok(receipt)
}

fn sha_field(receipt: &Value, field: &str) -> Option<String> {
    receipt[field]
        .as_str()
        .filter(|sha| valid_sha(sha))
        .map(str::to_owned)
}

fn apply(target: Target<'_>, action: Action<'_>, sha: &str, step: &mut HostStep<'_>) -> Result<()> {
    let (status, receipt, sha_key) = match action {
        Action::Firstmate(checkout) => {
            let old_sha = step.old_sha.as_deref().context("firstmate_head_missing")?;
            step.new_sha = Some(git(target, checkout, sha, Some(old_sha))?);
            return Ok(());
        }
        Action::Station => {
            let (status, bytes) = target.shell_status(STATION_APPLY, &[sha], PREFLIGHT_SECONDS)?;
            let receipt = parse_json(&bytes)
                .with_context(|| format!("station upgrade exited with {status}"))?;
            if status.success()
                && matches!(
                    receipt["status"].as_str(),
                    Some("queued" | "building" | "switching")
                )
            {
                let job = receipt["job"]
                    .as_str()
                    .filter(|job| {
                        job.len() == 32
                            && job.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    })
                    .context("station_job_id_invalid")?;
                let (status, bytes) = target
                    .shell_status(STATION_WAIT, &[job], APPLY_SECONDS)
                    .with_context(|| format!("waiting for station job {job}"))?;
                let result = parse_json(&bytes)
                    .with_context(|| format!("station job {job} exited with {status}"))?;
                ensure!(result["job"] == job, "station_job_id_mismatch");
                (status, result, "commit")
            } else {
                (status, receipt, "commit")
            }
        }
        Action::LinuxWorker => {
            let (status, bytes) =
                target.shell_status(WORKER_APPLY, &[WORKER_WRAPPER, sha], APPLY_SECONDS)?;
            let receipt = parse_json(&bytes)
                .with_context(|| format!("worker upgrade exited with {status}"))?;
            (status, receipt, "new_sha")
        }
    };
    let outcome = receipt["status"].as_str().unwrap_or("unknown");
    let reason = receipt["reason"].as_str().unwrap_or("no reason reported");
    if let Some(old_sha) = sha_field(&receipt, "old_sha") {
        step.old_sha = Some(old_sha);
    }
    if outcome == "rolled_back" && receipt["rollback"] == "healthy" {
        step.new_sha = step.old_sha.clone();
    }
    let rollback = receipt["rollback"].as_str().unwrap_or("unreported");
    ensure!(
        status.success() && outcome == "upgraded",
        "{outcome}: {reason} (rollback: {rollback})"
    );
    step.new_sha = sha_field(&receipt, sha_key);
    ensure!(step.new_sha.as_deref() == Some(sha), "upgrade_sha_mismatch");
    if let Some(health) = receipt.get("health") {
        step.detail = format!("health {health}");
    }
    Ok(())
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    ensure!(
        valid_sha(&options.sha),
        "--ref must be a lowercase 40-character commit SHA"
    );
    let fleet = schema::load(&options.config)?;
    let plan = ordered_hosts(&fleet, options.component);
    ensure!(!plan.is_empty(), "no hosts declare the target capability");
    let mut receipt = UpgradeReceipt {
        component: options.component,
        target_sha: &options.sha,
        mode: if options.apply {
            Mode::Apply
        } else {
            Mode::DryRun
        },
        status: Status::Ready,
        hosts: plan.iter().map(|(id, _)| HostStep::new(id)).collect(),
    };

    let actions = plan
        .iter()
        .zip(&mut receipt.hosts)
        .map(|((_, host), step)| {
            let target = target(host);
            match preflight(target, host, options.component, &options.sha) {
                Ok((action, old_sha)) => {
                    step.preflight = "passed";
                    step.old_sha = old_sha;
                    Some((target, action))
                }
                Err(error) => {
                    step.preflight = "failed";
                    step.status = "failed";
                    step.detail = format!("{error:#}");
                    None
                }
            }
        })
        .collect::<Vec<_>>();

    if actions.iter().any(Option::is_none) {
        receipt.status = Status::PreflightFailed;
    } else if options.apply {
        receipt.status = Status::Upgraded;
        for ((target, action), step) in actions.into_iter().flatten().zip(&mut receipt.hosts) {
            step.detail = "selected requested commit".into();
            if let Err(error) = apply(target, action, &options.sha, step) {
                step.status = "failed";
                step.detail = format!("{error:#}");
                receipt.status = Status::ApplyFailed;
                break;
            }
            step.status = "upgraded";
        }
    } else {
        for step in &mut receipt.hosts {
            step.status = "planned";
            step.detail = "preflight passed".into();
        }
    }

    if options.json {
        crate::json(out, &receipt)?;
    } else {
        writeln!(
            out,
            "{:?} {}   {:?}   {:?}",
            receipt.component, receipt.target_sha, receipt.mode, receipt.status
        )?;
        writeln!(
            out,
            "{:<18} {:<11} {:<9} {:<40} {:<40} DETAIL",
            "HOST", "PREFLIGHT", "STATUS", "OLD SHA", "NEW SHA"
        )?;
        for step in &receipt.hosts {
            writeln!(
                out,
                "{:<18} {:<11} {:<9} {:<40} {:<40} {}",
                step.id,
                step.preflight,
                step.status,
                step.old_sha.as_deref().unwrap_or("—"),
                step.new_sha.as_deref().unwrap_or("—"),
                crate::terminal(&step.detail)
            )?;
        }
    }
    Ok(crate::exit(matches!(
        receipt.status,
        Status::PreflightFailed | Status::ApplyFailed
    )))
}

const STATION_PREFLIGHT: &str = r#"
set -eu
command -v agent-kit >/dev/null 2>&1 || exit 10
exec agent-kit observe --state-dir "$HOME/.agents/state/observation" serve upgrade --dry-run
"#;

const STATION_CURRENT: &str = r#"
exec agent-kit observe --state-dir "$HOME/.agents/state/observation" serve cli-link --check --json
"#;

const STATION_APPLY: &str = r#"
exec agent-kit observe --state-dir "$HOME/.agents/state/observation" serve upgrade --ref "$1" --json
"#;

// Agent Kit publishes result.json by atomic rename. Watch the parent directory
// and read the snapshot again after registering to cover a fast job or rename.
const STATION_WAIT: &str = r#"
exec /usr/bin/python3 - "$HOME/.agents/state/observation/serve/upgrade-jobs/$1" <<'PY'
import json
import os
import select
import sys

directory = sys.argv[1]

def terminal_result():
    with open(os.path.join(directory, "result.json"), "rb") as result:
        data = result.read(1024 * 1024 + 1)
    if len(data) > 1024 * 1024:
        raise ValueError("oversized upgrade result")
    if json.loads(data)["status"] not in {"queued", "building", "switching"}:
        sys.stdout.buffer.write(data)
        return True
    return False

if not terminal_result():
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
        with select.kqueue() as queue:
            event = select.kevent(fd, filter=select.KQ_FILTER_VNODE,
                                  flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                  fflags=select.KQ_NOTE_WRITE)
            queue.control([event], 0)
            while not terminal_result():
                queue.control(None, 1)
    finally:
        os.close(fd)
PY
"#;

const WORKER_PREFLIGHT: &str = r#"
[ -f "$1" ] && [ -x "$1" ] || exit 10
sudo -n -l "$1" "$2" >/dev/null || exit 11
commit=/opt/omnigent/current/commit
if [ -f "$commit" ]; then head -c 42 "$commit"; fi
"#;

const WORKER_APPLY: &str = r#"
exec sudo -n "$1" "$2"
"#;

const FIRSTMATE: &str = r#"
set -eu
fail() { printf '%s\n' "$1"; exit 1; }
case "$1" in '~/'*) path="$HOME/${1#\~/}" ;; *) path=$1 ;; esac
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY
export GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0 GIT_NO_REPLACE_OBJECTS=1
cd "$path" || fail firstmate_checkout_missing
[ "$(git rev-parse --is-inside-work-tree)" = true ] &&
    [ "$(git rev-parse --show-prefix)" = '' ] || fail firstmate_invalid_worktree
git remote get-url origin >/dev/null || fail firstmate_origin_missing
check_clean() {
    result=$(
        { git -c core.fsmonitor=false -c core.untrackedCache=false status --porcelain \
            --untracked-files=all --ignore-submodules=none ||
          printf '\nfirstmate_status_failed\n'; } |
        awk '
            $0 == "firstmate_status_failed" { failed = 1 }
            NF { dirty = 1 }
            END {
                if (failed) print "firstmate_status_failed"
                else if (dirty) print "firstmate_dirty_worktree"
            }'
    ) || fail firstmate_status_failed
    [ -z "$result" ] || fail "$result"
}
check_clean
head=$(git rev-parse --verify HEAD) || fail firstmate_head_missing
if [ -n "$3" ]; then
    [ "$head" = "$3" ] || fail firstmate_head_changed
    git fetch --no-recurse-submodules --no-auto-maintenance origin >&2 || fail firstmate_fetch_failed
    check_clean
    [ "$(git rev-parse --verify HEAD)" = "$3" ] || fail firstmate_head_changed
    [ "$(git cat-file -t "$2")" = commit ] &&
        git merge-base --is-ancestor HEAD "$2" || fail firstmate_not_fast_forward
    git merge --ff-only --no-overwrite-ignore "$2" >&2 || fail firstmate_merge_failed
    head=$(git rev-parse --verify HEAD) || fail firstmate_head_missing
    [ "$head" = "$2" ] || fail firstmate_sha_mismatch
fi
printf '%s\n' "$head"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_lowercase_sha_only() {
        assert!(valid_sha("1234567890abcdef1234567890abcdef12345678"));
        for value in [
            "123",
            "--flag",
            "$(cmd)",
            " main ",
            "Abcdef1234567890abcdef1234567890abcdef12",
        ] {
            assert!(!valid_sha(value));
        }
    }

    #[test]
    fn host_order_uses_topology_then_profile_with_capability_filtering() {
        let mut fleet: Fleet = serde_yaml_ng::from_str(
            r#"
schema_version: "2"
rung: 3
hosts:
  a-laptop: {profile: laptop, connection: {kind: local}, capabilities: [firstmate]}
  b-worker: {profile: linux-worker, connection: {kind: ssh, identity: worker.example}, capabilities: [firstmate]}
  c-station: {profile: station, connection: {kind: ssh, identity: station.example}, capabilities: [firstmate]}
  d-control: {profile: station, connection: {kind: ssh, identity: control.example}, capabilities: [firstmate, omnigent]}
  e-skip: {profile: linux-worker, connection: {kind: ssh, identity: skip.example}, capabilities: [core]}
topology:
  control_plane: {omnigent_host: d-control, exposure: localhost}
"#,
        ).unwrap();
        let ids = |fleet: &Fleet, component| {
            ordered_hosts(fleet, component)
                .iter()
                .map(|(id, _)| id.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(&fleet, Component::Firstmate),
            ["d-control", "c-station", "b-worker", "a-laptop"]
        );
        assert_eq!(ids(&fleet, Component::Omnigent), ["d-control"]);
        fleet.topology.control_plane = None;
        assert_eq!(
            ids(&fleet, Component::Firstmate),
            ["c-station", "d-control", "b-worker", "a-laptop"]
        );
    }
}
