//! OS desktop notification adapter (`os_desktop`).
//!
//! macOS: prefers `terminal-notifier`, falls back to `/usr/bin/osascript` using
//! `on run argv` (never string interpolation).
//! Linux: uses `notify-send` only when `DISPLAY` or `WAYLAND_DISPLAY` is set.
//! Headless / unavailable environments return `Skipped { reason: "unavailable" }`.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use super::{
    ChannelAvailability, DeliveryOutcome, NotificationChannel, NotificationChannelKind,
    NotificationEvent,
};

pub const OSASCRIPT_SCRIPT: &str = "on run argv\n\
display notification (item 1 of argv) with title (item 2 of argv) subtitle (item 3 of argv)\n\
end run";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopOs {
    MacOs,
    Linux,
    Other,
}

impl DesktopOs {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

#[derive(Clone, Debug)]
pub struct OsDesktopEnv {
    pub os: DesktopOs,
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub ssh_connection: Option<String>,
    pub ssh_tty: Option<String>,
    pub ci: Option<String>,
    pub has_terminal_notifier: bool,
    pub has_osascript: bool,
    pub has_notify_send: bool,
}

impl OsDesktopEnv {
    pub fn detect() -> Self {
        let env_nonempty = |key: &str| std::env::var(key).ok().filter(|v| !v.trim().is_empty());
        Self {
            os: DesktopOs::current(),
            display: env_nonempty("DISPLAY"),
            wayland_display: env_nonempty("WAYLAND_DISPLAY"),
            ssh_connection: env_nonempty("SSH_CONNECTION"),
            ssh_tty: env_nonempty("SSH_TTY"),
            ci: env_nonempty("CI"),
            has_terminal_notifier: which_exists("terminal-notifier"),
            has_osascript: Path::new("/usr/bin/osascript").is_file(),
            has_notify_send: which_exists("notify-send"),
        }
    }

    pub fn select_backend(&self) -> Option<OsBackend> {
        if self.ci.is_some() || self.ssh_connection.is_some() || self.ssh_tty.is_some() {
            return None;
        }
        match self.os {
            DesktopOs::MacOs => {
                if self.has_terminal_notifier {
                    Some(OsBackend::TerminalNotifier)
                } else if self.has_osascript {
                    Some(OsBackend::Osascript)
                } else {
                    None
                }
            }
            DesktopOs::Linux => {
                if (self.display.is_some() || self.wayland_display.is_some())
                    && self.has_notify_send
                {
                    Some(OsBackend::NotifySend)
                } else {
                    None
                }
            }
            DesktopOs::Other => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsBackend {
    TerminalNotifier,
    Osascript,
    NotifySend,
}

type RunnerFn =
    Arc<dyn Fn(OsBackend, &NotificationEvent, Duration) -> DeliveryOutcome + Send + Sync>;

pub struct OsDesktopChannel {
    id: String,
    env: OsDesktopEnv,
    runner: RunnerFn,
}

impl OsDesktopChannel {
    pub fn new(id: impl Into<String>) -> Self {
        Self::with_env_and_runner(id, OsDesktopEnv::detect(), Arc::new(run_backend_command))
    }

    pub fn with_env(id: impl Into<String>, env: OsDesktopEnv) -> Self {
        Self::with_env_and_runner(id, env, Arc::new(run_backend_command))
    }

    pub fn with_env_and_runner(id: impl Into<String>, env: OsDesktopEnv, runner: RunnerFn) -> Self {
        Self {
            id: id.into(),
            env,
            runner,
        }
    }
}

impl NotificationChannel for OsDesktopChannel {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> NotificationChannelKind {
        NotificationChannelKind::OsDesktop
    }

    fn availability(&self) -> ChannelAvailability {
        if self.env.select_backend().is_some() {
            ChannelAvailability::Available
        } else {
            ChannelAvailability::Unavailable {
                reason: "unavailable".into(),
            }
        }
    }

    fn deliver(&self, event: &NotificationEvent, timeout: Duration) -> DeliveryOutcome {
        let Some(backend) = self.env.select_backend() else {
            return DeliveryOutcome::Skipped {
                reason: "unavailable".into(),
            };
        };
        (self.runner)(backend, event, timeout)
    }
}

pub fn backend_command(backend: OsBackend, event: &NotificationEvent) -> (String, Vec<String>) {
    let title = format!("Keel · {}", event.severity.as_str());
    let subtitle = format!("[{}] {}", event.source_host, event.kind.as_str());
    let body = event.summary.clone();
    match backend {
        OsBackend::TerminalNotifier => {
            let args = vec![
                "-title".into(),
                title,
                "-subtitle".into(),
                subtitle,
                "-message".into(),
                body,
                "-group".into(),
                event.dedupe_key.clone(),
            ];
            ("terminal-notifier".into(), args)
        }
        OsBackend::Osascript => (
            "/usr/bin/osascript".into(),
            vec![
                "-e".into(),
                OSASCRIPT_SCRIPT.into(),
                "--".into(),
                body,
                title,
                subtitle,
            ],
        ),
        OsBackend::NotifySend => {
            let urgency = match event.severity {
                crate::schema::NotificationSeverity::Critical => "critical",
                crate::schema::NotificationSeverity::Warn => "normal",
                crate::schema::NotificationSeverity::Info => "low",
            };
            (
                "notify-send".into(),
                vec![
                    "--app-name=Keel".into(),
                    format!("--urgency={urgency}"),
                    "--".into(),
                    format!("{title} — {subtitle}"),
                    body,
                ],
            )
        }
    }
}

fn run_backend_command(
    backend: OsBackend,
    event: &NotificationEvent,
    timeout: Duration,
) -> DeliveryOutcome {
    let (program, args) = backend_command(backend, event);
    let child = match Command::new(&program)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            return DeliveryOutcome::Skipped {
                reason: "unavailable".into(),
            };
        }
    };
    match crate::job_wait::timed_wait(child, timeout) {
        Ok(status) if status.success() => DeliveryOutcome::Delivered { http_status: None },
        Ok(_) => DeliveryOutcome::Failed {
            retryable: false,
            http_status: None,
            reason: "os_exit".into(),
        },
        Err(_) => DeliveryOutcome::Failed {
            retryable: false,
            http_status: None,
            reason: "timeout".into(),
        },
    }
}

fn which_exists(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return true;
        }
    }
    false
}
