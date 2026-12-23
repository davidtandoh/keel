use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::{exit, json, ops_files, schema};
use schema::{Fleet, Profile, Schedule, ScheduleKind};

#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    pub action: Action,
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum Action {
    List,
    Render {
        #[arg(long)]
        output_dir: Option<PathBuf>,
        #[arg(long, requires = "output_dir")]
        apply: bool,
    },
    Next {
        #[arg(long)]
        now: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Launchd,
    Systemd,
}

impl From<Profile> for Platform {
    fn from(profile: Profile) -> Self {
        match profile {
            Profile::Station | Profile::Laptop => Self::Launchd,
            Profile::LinuxWorker => Self::Systemd,
        }
    }
}

#[derive(Serialize)]
pub struct Job<'a> {
    pub host: &'a str,
    pub platform: Platform,
    pub id: &'a str,
    pub kind: &'static str,
    pub status: &'static str,
    cron: &'a str,
    #[serde(skip)]
    schedule: &'a Schedule,
    #[serde(skip)]
    local: bool,
}

impl Job<'_> {
    pub fn label(&self) -> String {
        format!("io.keel.{}", self.id)
    }
}

fn targets(schedule: &Schedule, id: &str) -> bool {
    schedule.host == "all" || schedule.host == id
}

pub fn jobs(fleet: &Fleet) -> Vec<Job<'_>> {
    let mut jobs = Vec::new();
    for (id, host) in &fleet.hosts {
        for schedule in &fleet.schedules {
            if !targets(schedule, id) {
                continue;
            }
            let kind = match schedule.kind {
                ScheduleKind::WatchResources => "watch-resources",
                ScheduleKind::InspectClean => "inspect-clean",
                ScheduleKind::TraceRetention => "trace-retention",
                ScheduleKind::Backpass => "backpass",
                ScheduleKind::ForkSync => "fork-sync",
                ScheduleKind::CiHealth => "ci-health",
                ScheduleKind::ToolUpdate => "tool-update",
                ScheduleKind::StateBackup => "state-backup",
                ScheduleKind::NotifyEval => "notify-eval",
            };
            jobs.push(Job {
                host: id,
                platform: host.profile.into(),
                id: &schedule.id,
                kind,
                status: if schedule.kind.implemented() {
                    "implemented"
                } else {
                    "unimplemented"
                },
                cron: &schedule.cron,
                schedule,
                local: matches!(host.connection, crate::schema::Connection::Local {}),
            });
        }
    }
    jobs.sort_unstable_by_key(|job| (job.host, job.id));
    jobs
}

struct Field {
    values: Vec<u8>,
    wildcard: bool,
    full: bool,
}

impl Field {
    fn parse(text: &str, low: u8, high: u8, names: &[&str]) -> Result<Self> {
        let number = |word: &str| -> Result<u8> {
            let value = names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(word))
                .map(|index| index as u8 + low)
                .map_or_else(|| word.parse(), Ok)?;
            ensure!(
                (low..=high).contains(&value),
                "cron value outside {low}..={high}"
            );
            Ok(value)
        };
        let mut seen = [false; 60];
        for item in text.split(',') {
            let (base, step) = item.split_once('/').map_or(Ok((item, 1)), |(base, step)| {
                let step = step.parse::<u8>()?;
                ensure!(step > 0, "cron step must be positive");
                Ok((base, step))
            })?;
            let (start, end) = if base == "*" {
                (low, high)
            } else if let Some((start, end)) = base.split_once('-') {
                (number(start)?, number(end)?)
            } else {
                ensure!(
                    !item.contains('/'),
                    "cron step requires a range or wildcard"
                );
                let value = number(base)?;
                (value, value)
            };
            ensure!(start <= end, "cron range is reversed");
            for value in (start..=end).step_by(step.into()) {
                seen[usize::from(value)] = true;
            }
        }
        if !names.is_empty() && low == 0 {
            seen[0] |= seen[7];
            seen[7] = false;
        }
        let values: Vec<_> = (low..=high).filter(|n| seen[usize::from(*n)]).collect();
        let width = if low == 0 && high == 7 {
            7
        } else {
            high - low + 1
        };
        Ok(Self {
            full: values.len() == usize::from(width),
            values,
            wildcard: text.starts_with('*'),
        })
    }

    fn systemd(&self) -> String {
        if self.full {
            "*".into()
        } else {
            self.values
                .iter()
                .map(|n| format!("{n:02}"))
                .collect::<Vec<_>>()
                .join(",")
        }
    }
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

struct Cron {
    minute: Field,
    hour: Field,
    day: Field,
    month: Field,
    weekday: Field,
}

impl Cron {
    fn parse(text: &str) -> Result<Self> {
        let fields: Vec<_> = text.split_ascii_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields.as_slice() else {
            bail!("cron requires five fields");
        };
        Ok(Self {
            minute: Field::parse(minute, 0, 59, &[])?,
            hour: Field::parse(hour, 0, 23, &[])?,
            day: Field::parse(day, 1, 31, &[])?,
            month: Field::parse(month, 1, 12, &MONTHS)?,
            weekday: Field::parse(weekday, 0, 7, &WEEKDAYS)?,
        })
    }

    fn day_rules(&self) -> impl Iterator<Item = (Option<&Field>, Option<&Field>)> {
        let day = Some(&self.day);
        let weekday = Some(&self.weekday);
        if self.day.wildcard || self.weekday.wildcard {
            [Some((day, weekday)), None]
        } else {
            [Some((day, None)), Some((None, weekday))]
        }
        .into_iter()
        .flatten()
    }

    fn next(&self, wall_seconds: i64) -> Option<i64> {
        let start = wall_seconds.div_euclid(86400);
        // A full Gregorian cycle covers every month/day/weekday combination.
        for index in start..=start + 146_097 {
            let (year, month, day) = civil_date(index);
            if year > 9999 {
                break;
            }
            let weekday = (index + 4).rem_euclid(7) as u8;
            if !self.month.values.contains(&month)
                || !self.day_rules().any(|(dom, dow)| {
                    dom.is_none_or(|field| field.values.contains(&day))
                        && dow.is_none_or(|field| field.values.contains(&weekday))
                })
            {
                continue;
            }
            for &hour in &self.hour.values {
                for &minute in &self.minute.values {
                    let due = index * 86400 + i64::from(hour) * 3600 + i64::from(minute) * 60;
                    if due > wall_seconds {
                        return Some(due);
                    }
                }
            }
        }
        None
    }

    fn systemd(&self) -> String {
        let mut lines = String::new();
        for (day, weekday) in self.day_rules() {
            lines.push_str("OnCalendar=");
            if let Some(field) = weekday.filter(|field| !field.full) {
                let days: Vec<_> = field
                    .values
                    .iter()
                    .map(|n| WEEKDAYS[usize::from(*n)])
                    .collect();
                lines.push_str(&days.join(","));
                lines.push(' ');
            }
            let day = day.map_or_else(|| "*".into(), Field::systemd);
            let month = self.month.systemd();
            let hour = self.hour.systemd();
            let minute = self.minute.systemd();
            lines.push_str(&format!("*-{month}-{day} {hour}:{minute}:00\n"));
        }
        lines
    }

    fn launchd(&self) -> Result<String> {
        fn entries(field: Option<&Field>) -> Vec<Option<u8>> {
            field.filter(|f| !f.full).map_or_else(
                || vec![None],
                |f| f.values.iter().copied().map(Some).collect(),
            )
        }

        let mut out = String::new();
        for (day, weekday) in self.day_rules() {
            let options = [
                entries(Some(&self.minute)),
                entries(Some(&self.hour)),
                entries(day),
                entries(Some(&self.month)),
                entries(weekday),
            ];
            let mut indices = [0; 5];
            let count: usize = options.iter().map(Vec::len).product();
            ensure!(
                count <= 8192,
                "cron requires more than 8192 launchd calendar entries"
            );
            for _ in 0..count {
                out.push_str("<dict>");
                for (index, key) in ["Minute", "Hour", "Day", "Month", "Weekday"]
                    .into_iter()
                    .enumerate()
                {
                    if let Some(n) = options[index][indices[index]] {
                        write!(out, "<key>{key}</key><integer>{n}</integer>")?;
                    }
                }
                out.push_str("</dict>\n");
                for (index, counter) in indices.iter_mut().enumerate() {
                    *counter += 1;
                    if *counter < options[index].len() {
                        break;
                    }
                    *counter = 0;
                }
            }
        }
        Ok(out)
    }
}

// March-based Gregorian conversion. Day zero is 1970-01-01.
fn day_index(year: i64, month: u8, day: u8) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let y = year.rem_euclid(400);
    let m = i64::from(month) + if month > 2 { -3 } else { 9 };
    era * 146_097 + y * 365 + y / 4 - y / 100 + (153 * m + 2) / 5 + i64::from(day) - 1 - 719_468
}

fn civil_date(index: i64) -> (i64, u8, u8) {
    let index = index + 719_468;
    let era = index.div_euclid(146_097);
    let d = index.rem_euclid(146_097);
    let y = (d - d / 1460 + d / 36_524 - d / 146_096) / 365;
    let day_of_year = d - (365 * y + y / 4 - y / 100);
    let m = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * m + 2) / 5 + 1;
    let month = m + if m < 10 { 3 } else { -9 };
    (
        era * 400 + y + i64::from(month <= 2),
        month as u8,
        day as u8,
    )
}

struct WallTime {
    seconds: i64,
    suffix: String,
}

impl WallTime {
    fn utc_now() -> Result<Self> {
        Ok(Self {
            seconds: i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?,
            suffix: "Z".into(),
        })
    }

    fn parse(text: &str) -> Result<Self> {
        ensure!(
            text.is_ascii() && text.len() >= 20,
            "expected RFC3339 date and time"
        );
        let number = |part: &str| -> Result<u8> {
            ensure!(
                part.bytes().all(|b| b.is_ascii_digit()),
                "expected RFC3339 number"
            );
            Ok(part.parse()?)
        };
        ensure!(
            [&text[4..5], &text[7..8], &text[13..14], &text[16..17]] == ["-", "-", ":", ":"]
                && matches!(&text[10..11], "T" | "t"),
            "expected RFC3339 date and time"
        );
        let year = i64::from(number(&text[..2])?) * 100 + i64::from(number(&text[2..4])?);
        let (month, day) = (number(&text[5..7])?, number(&text[8..10])?);
        let (hour, minute, second) = (
            number(&text[11..13])?,
            number(&text[14..16])?,
            number(&text[17..19])?,
        );
        ensure!(
            year > 0 && (1..=12).contains(&month) && (1..=31).contains(&day),
            "invalid RFC3339 date"
        );
        let index = day_index(year, month, day);
        ensure!(
            civil_date(index) == (year, month, day),
            "invalid RFC3339 date"
        );
        ensure!(
            hour < 24 && minute < 60 && second < 60,
            "invalid RFC3339 time"
        );
        let mut zone = &text[19..];
        if let Some(fraction) = zone.strip_prefix('.') {
            zone = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
            ensure!(
                zone.len() < fraction.len(),
                "missing RFC3339 fractional digits"
            );
        }
        let suffix = if matches!(zone, "Z" | "z") {
            "Z"
        } else {
            ensure!(
                zone.len() == 6
                    && matches!(&zone[..1], "+" | "-")
                    && &zone[3..4] == ":"
                    && number(&zone[1..3])? < 24
                    && number(&zone[4..6])? < 60,
                "invalid RFC3339 offset"
            );
            zone
        };
        Ok(Self {
            seconds: index * 86400
                + i64::from(hour) * 3600
                + i64::from(minute) * 60
                + i64::from(second),
            suffix: suffix.into(),
        })
    }

    fn format(&self, seconds: i64) -> String {
        let (year, month, day) = civil_date(seconds.div_euclid(86400));
        let time = seconds.rem_euclid(86400);
        let (hour, minute) = (time / 3600, time / 60 % 60);
        format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:00{}",
            self.suffix
        )
    }
}

#[cfg(feature = "ui")]
pub fn overview(fleet: &Fleet) -> Vec<serde_json::Value> {
    let now = WallTime::utc_now().ok();
    fleet
        .schedules
        .iter()
        .map(|schedule| {
            let platforms: BTreeMap<_, _> = fleet
                .hosts
                .iter()
                .filter(|(id, _)| targets(schedule, id))
                .map(|(id, host)| (id, Platform::from(host.profile)))
                .collect();
            let platform = platforms.values().next().filter(|first| {
                platforms.values().all(|candidate| candidate == *first)
            });
            let next_due = now.as_ref().and_then(|now| {
                Cron::parse(&schedule.cron)
                    .ok()?
                    .next(now.seconds)
                    .map(|due| now.format(due))
            });
            serde_json::json!({
                "id": schedule.id, "host": schedule.host, "cron": schedule.cron,
                "kind": schedule.kind, "platform": platform, "platforms_by_host": platforms,
                "dry_run": schedule.dry_run.or_else(|| matches!(schedule.kind, ScheduleKind::InspectClean | ScheduleKind::StateBackup).then_some(true)),
                "next_due_utc": next_due
            })
        })
        .collect()
}

pub const PLIST_OWNER: &str = "<!-- Generated by Keel schedule -->";
pub const SYSTEMD_OWNER: &str = "# Generated by Keel schedule";

#[derive(Serialize)]
struct Rendered {
    path: PathBuf,
    content: String,
}

fn schedule_path(path: &Path) -> Result<PathBuf> {
    let path = ops_files::checked_path(path)?;
    ensure!(
        path.to_str().is_some_and(|path| path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._- ".contains(&c))),
        "path contains unsupported scheduler characters"
    );
    Ok(path)
}

fn render(job: &Job<'_>, cron: &Cron, config: &Path) -> Result<Vec<Rendered>> {
    let mut argv = vec!["/usr/bin/env"];
    let backup_dest;
    let mlflow_db;
    let executable;
    match job.schedule.kind {
        ScheduleKind::Backpass => {
            executable =
                keel::schedule_provider::binary(job.local, job.platform == Platform::Launchd)?;
            argv = vec![&executable, "retro", "digest", "--json"];
            if job.local {
                argv.extend([
                    "--config",
                    config.to_str().context("config path must be UTF-8")?,
                ]);
            }
        }
        ScheduleKind::InspectClean => {
            argv.extend(["keel", "inspect", "--clean", "--json"]);
            if job.schedule.dry_run == Some(false) {
                argv.push("--apply");
            }
        }
        ScheduleKind::WatchResources => argv.extend(["keel", "governor", "status", "--json"]),
        ScheduleKind::NotifyEval => argv.extend([
            "keel",
            "notify",
            "eval",
            "--config",
            config.to_str().context("config path must be UTF-8")?,
            "--json",
        ]),
        ScheduleKind::ToolUpdate => argv.extend(["keel", "doctor", "--json"]),
        ScheduleKind::StateBackup => {
            argv.extend([
                "keel",
                "backup",
                "--config",
                config.to_str().context("config path must be UTF-8")?,
                "--json",
            ]);
            backup_dest = backup_argument(config, job.schedule.backup_dest.as_deref())?;
            mlflow_db = backup_argument(config, job.schedule.mlflow_db.as_deref())?;
            if let Some(path) = &backup_dest {
                argv.extend(["--dest", path]);
            }
            if let Some(path) = &mlflow_db {
                argv.extend(["--mlflow-db", path]);
            }
            if job.schedule.dry_run == Some(false) {
                argv.push("--apply");
            }
        }
        _ => anyhow::bail!("schedule kind {} has no implemented provider", job.kind),
    }
    let label = job.label();
    let file = |extension, content| Rendered {
        path: Path::new(job.host).join(format!("{label}.{extension}")),
        content,
    };
    Ok(match job.platform {
        Platform::Launchd => {
            let args: String = argv
                .iter()
                .map(|argument| format!("<string>{argument}</string>"))
                .collect();
            vec![file(
                "plist",
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{PLIST_OWNER}\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{label}</string>\n<key>ProgramArguments</key><array>{args}</array>\n<key>StartCalendarInterval</key><array>\n{}</array>\n</dict></plist>\n",
                    cron.launchd()?
                ),
            )]
        }
        Platform::Systemd => {
            let command = argv
                .iter()
                .map(|arg| format!("\"{arg}\""))
                .collect::<Vec<_>>()
                .join(" ");
            vec![
                file(
                    "service",
                    format!(
                        "{SYSTEMD_OWNER}\n[Unit]\nDescription=Keel {}\n\n[Service]\nType=oneshot\nExecStart={command}\n",
                        job.id
                    ),
                ),
                file(
                    "timer",
                    format!(
                        "{SYSTEMD_OWNER}\n[Unit]\nDescription=Keel {} schedule\n\n[Timer]\n{}AccuracySec=1s\nUnit={label}.service\n\n[Install]\nWantedBy=timers.target\n",
                        job.id,
                        cron.systemd()
                    ),
                ),
            ]
        }
    })
}

fn backup_argument(config: &Path, path: Option<&str>) -> Result<Option<String>> {
    path.map(|path| {
        if path.starts_with("~/") {
            return Ok(path.to_owned());
        }
        let parent = config.parent().context("config path has no parent")?;
        parent
            .join(path)
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("backup path must be UTF-8"))
    })
    .transpose()
}

pub fn run(options: Options, out: &mut impl Write) -> Result<std::process::ExitCode> {
    let config = options.config.as_deref().context("--config is required")?;
    let fleet = schema::load(config)?;
    let jobs = jobs(&fleet);
    let crons: BTreeMap<_, _> = fleet
        .schedules
        .iter()
        .map(|schedule| {
            let cron =
                Cron::parse(&schedule.cron).with_context(|| format!("schedule {}", schedule.id))?;
            Ok((schedule.id.as_str(), cron))
        })
        .collect::<Result<_>>()?;

    match options.action {
        Action::List => {
            if options.json {
                json(out, &jobs)?;
            } else {
                for job in &jobs {
                    let platform = match job.platform {
                        Platform::Launchd => "launchd",
                        Platform::Systemd => "systemd",
                    };
                    writeln!(
                        out,
                        "{}  {}  {}  {}  {}  {}",
                        job.host, platform, job.id, job.kind, job.cron, job.status
                    )?;
                }
            }
        }
        Action::Render { output_dir, apply } => {
            let config = schedule_path(config)?;
            let mut files = Vec::new();
            let mut warnings = Vec::new();
            let mut size = 0;
            for job in &jobs {
                if !job.schedule.kind.implemented() {
                    let warning = format!(
                        "skipping unimplemented schedule kind {} on {}",
                        job.kind, job.host
                    );
                    if !options.json {
                        eprintln!("warning: {warning}");
                    }
                    warnings.push(warning);
                    continue;
                }
                let cron = crons.get(job.id).context("missing parsed schedule")?;
                for file in render(job, cron, &config)? {
                    size += file.content.len();
                    ensure!(size <= 16 * 1024 * 1024, "rendered schedules exceed 16 MiB");
                    files.push(file);
                }
            }
            let root = output_dir.as_deref().map(schedule_path).transpose()?;
            if let Some(root) = root.filter(|_| apply) {
                write_units(&root, &files)?;
            }
            if options.json {
                json(
                    out,
                    &serde_json::json!({"status": if apply {"applied"} else {"planned"}, "files": files, "warnings":warnings}),
                )?;
            } else {
                for file in &files {
                    writeln!(out, "# {}\n{}", file.path.display(), file.content)?;
                }
            }
        }
        Action::Next { now } => {
            let now = match now {
                Some(value) => WallTime::parse(&value)?,
                None => WallTime::utc_now()?,
            };
            let offsets: BTreeMap<_, _> = crons
                .iter()
                .filter(|(id, _)| {
                    jobs.iter()
                        .any(|job| job.id == **id && job.schedule.kind.implemented())
                })
                .filter_map(|(id, cron)| cron.next(now.seconds).map(|due| (*id, due)))
                .collect();
            let next = offsets.values().copied().min();
            let due: Vec<_> = jobs
                .iter()
                .filter(|job| next.is_some() && offsets.get(job.id).copied() == next)
                .collect();
            let skipped: Vec<_> = jobs
                .iter()
                .filter(|job| !job.schedule.kind.implemented())
                .collect();
            if !options.json {
                for job in &skipped {
                    writeln!(out, "{}  {}  unimplemented (skipped)", job.host, job.id)?;
                }
            }
            if options.json {
                json(
                    out,
                    &serde_json::json!({"next_at": next.map(|seconds| now.format(seconds)), "schedules": due,"skipped":skipped}),
                )?;
            } else if let Some(next) = next {
                writeln!(out, "{}", now.format(next))?;
                for job in due {
                    writeln!(out, "{}  {}", job.host, job.id)?;
                }
            } else {
                writeln!(out, "No upcoming schedule")?;
            }
        }
    }
    Ok(exit(false))
}

fn write_units(root: &Path, files: &[Rendered]) -> Result<()> {
    let mut pending = Vec::new();
    for file in files {
        let destination = ops_files::checked_path(&root.join(&file.path))?;
        match std::fs::symlink_metadata(&destination) {
            Ok(_) => {
                let existing = ops_files::open_regular(&destination)?;
                ensure!(
                    ops_files::read_bounded(&existing, file.content.len())?
                        == file.content.as_bytes(),
                    "existing unit differs: {}",
                    file.path.display()
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                pending.push((destination, file))
            }
            Err(error) => return Err(error.into()),
        }
    }
    for (path, file) in pending {
        let parent = path.parent().context("unit has no parent directory")?;
        std::fs::create_dir_all(parent)?;
        ops_files::create_new(
            &ops_files::checked_path(&path)?,
            file.content.as_bytes(),
            0o644,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(cron: &str, now: &str) -> Option<String> {
        let cron = Cron::parse(cron).unwrap();
        let now = WallTime::parse(now).unwrap();
        cron.next(now.seconds).map(|due| now.format(due))
    }

    #[test]
    fn leap_year_and_day_rule_union() {
        assert_eq!(
            next("0 0 29 feb *", "2096-02-29T00:00:00Z").as_deref(),
            Some("2104-02-29T00:00:00Z")
        );
        assert_eq!(
            next("0 0 31 * mon", "2026-12-27T00:00:00-04:30").as_deref(),
            Some("2026-12-28T00:00:00-04:30")
        );
        assert_eq!(next("0 0 31 feb *", "2026-01-01T00:00:00Z"), None);
        assert_eq!(
            next("0 0 * * 7", "2026-12-05T23:59:59.9Z").as_deref(),
            Some("2026-12-06T00:00:00Z")
        );
    }

    #[test]
    fn rejects_invalid_dates_and_cron() {
        assert!(WallTime::parse("2026-02-29T00:00:00Z").is_err());
        assert!(WallTime::parse("2026-01-01T00:00:00+24:00").is_err());
        assert!(Cron::parse("*/0 * * * *").is_err());
        assert!(Cron::parse("0 24 * * *").is_err());
    }
}
