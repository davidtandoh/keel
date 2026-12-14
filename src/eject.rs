use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;
use serde_json::Value;

use crate::process::bounded_output;
use crate::schedule::{self, PLIST_OWNER, Platform, SYSTEMD_OWNER};
use crate::{exit, json, ops_files, schema, terminal};

const MAX_UNIT_BYTES: usize = 4 * 1024 * 1024;
const MAX_HOOK_BYTES: usize = 1024 * 1024;

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long, conflicts_with = "apply")]
    dry_run: bool,
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Serialize)]
struct EjectPlan {
    kind: &'static str,
    status: &'static str,
    scope: &'static str,
    actions: Vec<Action>,
    preserved: Value,
}

#[derive(Serialize)]
struct Action {
    kind: &'static str,
    host: String,
    path: PathBuf,
    argv: Vec<String>,
    status: &'static str,
    detail: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    registrations: Vec<HookRegistration>,
    #[serde(skip)]
    operation: Option<Operation>,
}

#[derive(Serialize)]
struct HookRegistration {
    event: String,
    matcher: Option<String>,
    command: String,
}

enum Operation {
    Timer {
        platform: Platform,
        label: String,
    },
    Hooks {
        backup: PathBuf,
        original: Vec<u8>,
        updated: Vec<u8>,
    },
}

struct Native {
    platform: Platform,
    unit_dir: PathBuf,
}

impl Native {
    fn dir_for(platform: Platform, home: &Path) -> Result<PathBuf> {
        let root = match platform {
            Platform::Launchd => home.join("Library/LaunchAgents"),
            Platform::Systemd => std::env::var_os("XDG_CONFIG_HOME")
                .map_or_else(|| home.join(".config"), PathBuf::from)
                .join("systemd/user"),
        };
        ensure!(
            root.is_absolute(),
            "scheduler configuration root must be absolute"
        );
        ops_files::checked_path(&root)
    }

    fn new(home: &Path) -> Result<Self> {
        let platform = if cfg!(target_os = "macos") {
            Platform::Launchd
        } else {
            Platform::Systemd
        };
        let unit_dir = Self::dir_for(platform, home)?;
        Ok(Self { platform, unit_dir })
    }
}

fn timer_action(
    host: &str,
    platform: Platform,
    path: PathBuf,
    label: String,
    local: bool,
) -> Result<Action> {
    let path_text = path
        .to_str()
        .context("timer path must be UTF-8")?
        .to_owned();
    let argv = match platform {
        Platform::Launchd => vec!["launchctl".into(), "unload".into(), "-w".into(), path_text],
        Platform::Systemd => vec![
            "systemctl".into(),
            "--user".into(),
            "disable".into(),
            "--now".into(),
            "--".into(),
            format!("{label}.timer"),
        ],
    };
    let status = if !local {
        "remote"
    } else {
        match owned(&path, platform, &label)? {
            Some(true) => "planned",
            Some(false) => "unverified",
            None => "not_installed",
        }
    };
    let operation = (status == "planned").then_some(Operation::Timer { platform, label });
    Ok(Action {
        kind: "timer",
        host: host.into(),
        path,
        argv,
        status,
        detail: None,
        registrations: Vec::new(),
        operation,
    })
}

fn unit_name(platform: Platform, label: &str) -> String {
    match platform {
        Platform::Launchd => format!("{label}.plist"),
        Platform::Systemd => format!("{label}.timer"),
    }
}

fn owned(path: &Path, platform: Platform, label: &str) -> Result<Option<bool>> {
    let path = ops_files::checked_path(path)?;
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => ensure!(other?.is_file(), "scheduler entry must be a regular file"),
    }
    let file = ops_files::open_regular(&path)?;
    let bytes = ops_files::read_bounded(&file, MAX_UNIT_BYTES)?;
    let text = std::str::from_utf8(&bytes)?;
    let owns = match platform {
        Platform::Launchd => {
            text.lines().nth(1) == Some(PLIST_OWNER)
                && text
                    .lines()
                    .any(|line| line == format!("<key>Label</key><string>{label}</string>"))
        }
        Platform::Systemd => {
            text.lines().next() == Some(SYSTEMD_OWNER)
                && text
                    .lines()
                    .any(|line| line == format!("Unit={label}.service"))
        }
    };
    Ok(Some(owns))
}

fn timers(fleet: Option<&schema::Fleet>, native: &Native) -> Result<Vec<Action>> {
    let mut actions = Vec::new();
    let local = super::local_host(fleet);
    if let Some(fleet) = fleet {
        for job in schedule::jobs(fleet) {
            let eligible = job.host == local.id && job.platform == native.platform;
            let label = job.label();
            let file = unit_name(job.platform, &label);
            let path = if eligible {
                native.unit_dir.join(file)
            } else {
                // A local HOME does not identify another host's scheduler directory.
                let prefix = match job.platform {
                    Platform::Launchd => "~/Library/LaunchAgents",
                    Platform::Systemd => "~/.config/systemd/user",
                };
                Path::new(prefix).join(file)
            };
            let mut action = timer_action(job.host, job.platform, path, label, eligible)?;
            if !eligible && job.host == local.id {
                action.status = "platform_mismatch";
            }
            actions.push(action);
        }
    }
    // Include installed units that were removed from the current manifest.
    match fs::read_dir(&native.unit_dir) {
        Ok(entries) => {
            let mut labels = Vec::new();
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                let Some(label) = name.rsplit_once('.').map(|(label, _)| label) else {
                    continue;
                };
                let Some(id) = label.strip_prefix("io.keel.") else {
                    continue;
                };
                if !crate::schema::valid_id(id) || name != unit_name(native.platform, label) {
                    continue;
                }
                if !actions.iter().any(|action| action.path == entry.path()) {
                    ensure!(labels.len() < 1024, "too many installed Keel units");
                    labels.push(label.to_owned());
                }
            }
            labels.sort_unstable();
            for label in labels {
                let path = native.unit_dir.join(unit_name(native.platform, &label));
                actions.push(timer_action(local.id, native.platform, path, label, true)?);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(actions)
}

fn keel_hook(entry: &Value) -> Option<&str> {
    if entry.get("type").and_then(Value::as_str) != Some("command") {
        return None;
    }
    let command = entry.get("command")?.as_str()?;
    let mut words = command.split_ascii_whitespace();
    let (Some(tool), Some("hook"), Some(event)) = (words.next(), words.next(), words.next()) else {
        return None;
    };
    let direct = (tool == "keel" || (Path::new(tool).is_absolute() && tool.ends_with("/keel")))
        && tool
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
        && event
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && words.next().is_none()
        && !command.contains(['\r', '\n']);
    direct.then_some(command)
}

fn hooks(path: PathBuf, host: &str) -> Result<Option<Action>> {
    let path = ops_files::checked_path(&path)?;
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => ensure!(
            other?.is_file(),
            "hook configuration must be a regular file"
        ),
    }
    ops_files::require_outside_checkout(&path)?;
    let file = ops_files::open_regular(&path)?;
    let original = ops_files::read_bounded(&file, MAX_HOOK_BYTES)?;
    let mut document: Value = serde_json::from_slice(&original)?;
    let Some(events) = document.get_mut("hooks") else {
        return Ok(None);
    };
    let events = events.as_object_mut().context("hooks must be an object")?;
    let mut registrations = Vec::new();
    for (event, matchers) in events {
        let Some(groups) = matchers.as_array_mut() else {
            continue;
        };
        groups.retain_mut(|group| {
            let matcher = group
                .get("matcher")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let previous = entries.len();
            entries.retain(|entry| {
                let Some(command) = keel_hook(entry) else {
                    return true;
                };
                registrations.push(HookRegistration {
                    event: event.clone(),
                    matcher: matcher.clone(),
                    command: command.to_owned(),
                });
                false
            });
            previous == 0 || !entries.is_empty()
        });
    }
    if registrations.is_empty() {
        return Ok(None);
    }
    // Retain event keys and settings owned by other hooks.
    let mut updated = serde_json::to_vec_pretty(&document)?;
    updated.push(b'\n');
    ensure!(
        updated.len() <= MAX_HOOK_BYTES,
        "updated hook file exceeds 1 MiB"
    );
    let backup = ops_files::backup_path(&path, &original, MAX_HOOK_BYTES)?;
    Ok(Some(Action {
        kind: "hooks",
        host: host.into(),
        path,
        argv: Vec::new(),
        status: "planned",
        detail: Some(format!(
            "Unregister {} direct Keel hook commands. Backup {}",
            registrations.len(),
            backup.display()
        )),
        registrations,
        operation: Some(Operation::Hooks {
            backup,
            original,
            updated,
        }),
    }))
}

fn unregister(action: &Action, operation: &Operation) -> Result<()> {
    match operation {
        Operation::Hooks {
            backup,
            original,
            updated,
        } => ops_files::replace_with_backup(
            &action.path,
            backup,
            original,
            updated,
            MAX_HOOK_BYTES,
            || Ok(()),
        ),
        Operation::Timer { platform, label } => {
            ops_files::require_outside_checkout(&action.path)?;
            ensure!(
                owned(&action.path, *platform, label)? == Some(true),
                "timer ownership changed"
            );
            let [tool, args @ ..] = action.argv.as_slice() else {
                anyhow::bail!("timer command is missing");
            };
            // Native user service managers may block while talking to the
            // session bus. Bound each request to ten seconds.
            if *platform == Platform::Systemd {
                let fragment = bounded_output(
                    Command::new(tool).args([
                        "--user",
                        "show",
                        "--property=FragmentPath",
                        "--value",
                        "--",
                        &format!("{label}.timer"),
                    ]),
                    10,
                )?;
                ensure!(
                    Path::new(std::str::from_utf8(&fragment)?.trim()) == action.path,
                    "systemd active fragment does not match the owned unit"
                );
            }
            bounded_output(Command::new(tool).args(args), 10)?;
            Ok(())
        }
    }
}

pub fn run(options: Options, out: &mut impl Write) -> Result<std::process::ExitCode> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is required")?;
    ensure!(home.is_absolute(), "HOME must be absolute");
    let home = ops_files::checked_path(&home)?;
    ensure!(home.is_dir(), "HOME must be a directory");
    let native = Native::new(&home)?;
    let fleet = options.config.as_deref().map(schema::load).transpose()?;
    let mut actions = timers(fleet.as_ref(), &native)?;
    let local = super::local_host(fleet.as_ref());
    let codex = std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    let claude =
        std::env::var_os("CLAUDE_CONFIG_DIR").map_or_else(|| home.join(".claude"), PathBuf::from);
    ensure!(
        codex.is_absolute() && claude.is_absolute(),
        "harness configuration roots must be absolute"
    );
    for path in [codex.join("hooks.json"), claude.join("settings.json")] {
        if let Some(action) = hooks(path, local.id)? {
            actions.push(action);
        }
    }
    let mut plan = EjectPlan {
        kind: "eject",
        status: "planned",
        scope: "local",
        actions,
        preserved: serde_json::json!({
            "repositories": true, "git_history": true, "markdown_skills": true, "kb_records": true, "task_records": true
        }),
    };
    if options.apply {
        plan.status = "applied";
        for action in &mut plan.actions {
            if let Some(operation) = action.operation.take() {
                if plan.status == "failed" {
                    action.status = "skipped";
                    continue;
                }
                match unregister(action, &operation) {
                    Ok(()) => action.status = "unregistered",
                    Err(error) => {
                        plan.status = "failed";
                        action.status = "failed";
                        action.detail = Some(format!("{error:#}"));
                    }
                }
            } else if matches!(action.status, "unverified" | "platform_mismatch")
                && plan.status != "failed"
            {
                plan.status = "incomplete";
            }
        }
    }
    if options.json {
        json(out, &plan)?;
    } else {
        writeln!(out, "Keel eject {}", plan.status)?;
        for action in &plan.actions {
            writeln!(
                out,
                "{} {} {} {}",
                action.host,
                action.status,
                terminal(&action.path.display().to_string()),
                serde_json::to_string(&action.argv)?
            )?;
            for hook in &action.registrations {
                writeln!(
                    out,
                    "  {} {}",
                    terminal(&hook.event),
                    terminal(&hook.command)
                )?;
            }
            if let Some(detail) = &action.detail {
                writeln!(out, "  {}", terminal(detail))?;
            }
        }
        writeln!(
            out,
            "Preserved: repositories, Git history, Markdown skills, KB records and task records"
        )?;
    }
    Ok(exit(matches!(plan.status, "failed" | "incomplete")))
}
