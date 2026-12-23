use std::fs::{self, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;

use crate::{governor, local_host, probe, schema, terminal};

const CHECK_INTERVAL: Duration = Duration::from_secs(600);

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    pub(super) config: Option<PathBuf>,
    /// Atomically replace this JSON snapshot after each evaluation.
    #[arg(long)]
    state_out: Option<PathBuf>,
    #[arg(long)]
    once: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Serialize)]
struct Snapshot<'a> {
    #[serde(flatten)]
    governor: governor::Governor<'a>,
    pressure: Option<Pressure>,
    observed_unix_s: u64,
}

#[derive(Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum Pressure {
    #[cfg(any(target_os = "linux", test))]
    LinuxPsi {
        some: PsiWindow,
        full: Option<PsiWindow>,
    },
    #[cfg(any(target_os = "macos", test))]
    MacosMemorystatus { level: u8 },
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Serialize)]
struct PsiWindow {
    avg10: f64,
    avg60: f64,
    avg300: f64,
    total_us: u64,
}

#[cfg(any(target_os = "linux", test))]
fn parse_psi(text: &str) -> Option<Pressure> {
    fn percentage(value: &str, key: &str) -> Option<f64> {
        let number = value.strip_prefix(key)?.parse().ok()?;
        (0.0..=100.0).contains(&number).then_some(number)
    }
    let mut some = None;
    let mut full = None;
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        let slot = match fields.next()? {
            "some" => &mut some,
            "full" => &mut full,
            _ => return None,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(PsiWindow {
            avg10: percentage(fields.next()?, "avg10=")?,
            avg60: percentage(fields.next()?, "avg60=")?,
            avg300: percentage(fields.next()?, "avg300=")?,
            total_us: fields.next()?.strip_prefix("total=")?.parse().ok()?,
        });
        if fields.next().is_some() {
            return None;
        }
    }
    Some(Pressure::LinuxPsi { some: some?, full })
}

#[cfg(any(target_os = "macos", test))]
fn parse_memorystatus(text: &str) -> Option<Pressure> {
    let level: u8 = text.trim().parse().ok()?;
    (level <= 100).then_some(Pressure::MacosMemorystatus { level })
}

#[cfg(target_os = "linux")]
fn read_pressure() -> Option<Pressure> {
    const MAX_PSI_BYTES: u64 = 1024;
    let file = crate::input::open_regular(
        Path::new("/proc/pressure/memory"),
        std::fs::OpenOptions::new().read(true),
        false,
    )
    .ok()?;
    let mut text = String::new();
    file.take(MAX_PSI_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 > MAX_PSI_BYTES {
        return None;
    }
    parse_psi(&text)
}

#[cfg(target_os = "macos")]
fn read_pressure() -> Option<Pressure> {
    // The local sysctl should respond promptly. Missing support is optional metadata.
    const SYSCTL_DEADLINE_SECS: u64 = 2;
    let output = crate::process::Target::local()
        .shell(
            "/usr/sbin/sysctl -n kern.memorystatus_level",
            &[],
            SYSCTL_DEADLINE_SECS,
        )
        .ok()?;
    parse_memorystatus(std::str::from_utf8(&output).ok()?)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_pressure() -> Option<Pressure> {
    None
}

fn publish(path: &Path, content: &[u8]) -> Result<()> {
    let name = path.file_name().context("state output needs a filename")?;
    let path = path.with_file_name(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => ensure!(metadata.is_file(), "state output must be a regular file"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let temporary = path.with_file_name(format!(".keel-watch-{}-{nonce}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let mut publish = || -> io::Result<()> {
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&temporary, &path)
    };
    publish().with_context(|| format!("publish state; temporary file {}", temporary.display()))
}

fn evaluate(options: &Options, out: &mut impl Write) -> Result<()> {
    let fleet = crate::load_fleet(options.config.as_deref())?;
    let host = local_host(fleet.as_ref());
    let defaults = schema::Resources::default();
    let policy = host.model.map_or(&defaults, |model| &model.resources);
    let mut system = probe::system(host.target, false);
    let pressure = read_pressure();
    if let (Ok(sys), Some(sample)) = (&mut system, &pressure)
        && sys.metrics.active_memory_pressure.is_none()
    {
        sys.metrics.active_memory_pressure = match sample {
            #[cfg(any(target_os = "linux", test))]
            Pressure::LinuxPsi { some, .. } => Some(some.avg10 >= 10.0),
            #[cfg(any(target_os = "macos", test))]
            Pressure::MacosMemorystatus { level } => Some(*level <= 15),
        };
    }
    let metrics = probe::Metrics::default();
    let snapshot = Snapshot {
        governor: crate::governor_report(&system, &metrics, policy),
        pressure,
        observed_unix_s: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    };
    if options.json || options.state_out.is_some() {
        let mut content = Vec::new();
        crate::json(&mut content, &snapshot)?;
        if let Some(path) = &options.state_out {
            publish(path, &content).with_context(|| format!("write state {}", path.display()))?;
        }
        if options.json {
            out.write_all(&content)?;
        }
    }
    if !options.json {
        writeln!(
            out,
            "{}",
            format!("{:?}", snapshot.governor.state).to_ascii_uppercase()
        )?;
        for reason in &snapshot.governor.reasons {
            writeln!(out, "- {}", terminal(reason))?;
        }
    }
    out.flush()?;
    // Failure-isolated headless notification evaluation (Spec 46).
    let _ = crate::notify_cli::evaluate_headless_tick(fleet.as_ref(), Some(&snapshot.governor));
    Ok(())
}

pub fn run(options: Options, out: &mut impl Write) -> Result<ExitCode> {
    evaluate(&options, out)?;
    if !options.once {
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            // A newline requests an early evaluation. EOF closes the channel.
            for byte in BufReader::new(io::stdin().lock()).bytes() {
                match byte {
                    Ok(b'\n') if sender.send(Ok(())).is_err() => break,
                    Ok(_) => (),
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        break;
                    }
                }
            }
        });
        while let result @ (Ok(_) | Err(RecvTimeoutError::Timeout)) =
            receiver.recv_timeout(CHECK_INTERVAL)
        {
            if let Ok(event) = result {
                event.context("read watcher stdin")?;
            }
            evaluate(&options, out)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_psi_windows_and_rejects_invalid_rows() {
        let input = "some avg10=0.25 avg60=0.50 avg300=1.00 total=12345\nfull avg10=0.01 avg60=0.02 avg300=0.10 total=456\n";
        let pressure = parse_psi(input).unwrap();
        let Pressure::LinuxPsi { some, full } = pressure else {
            panic!("expected Linux PSI");
        };
        assert_eq!(
            some,
            PsiWindow {
                avg10: 0.25,
                avg60: 0.5,
                avg300: 1.0,
                total_us: 12345
            }
        );
        assert_eq!(full.unwrap().total_us, 456);
        let (first, _) = input.split_once('\n').unwrap();
        assert!(matches!(
            parse_psi(first),
            Some(Pressure::LinuxPsi { full: None, .. })
        ));
        assert!(parse_psi(&input.replace("0.25", "NaN")).is_none());
        assert!(parse_psi(&input.replace("full", "some")).is_none());
        assert!(parse_psi("full avg10=0 avg60=0 avg300=0 total=0").is_none());
        assert!(parse_psi("some avg10=0 avg60=0").is_none());
    }

    #[test]
    fn parses_macos_memory_level() {
        assert!(matches!(
            parse_memorystatus(" 37\n"),
            Some(Pressure::MacosMemorystatus { level: 37 })
        ));
        assert!(parse_memorystatus("0").is_some());
        assert!(parse_memorystatus("100").is_some());
        assert!(parse_memorystatus("101").is_none());
        assert!(parse_memorystatus("kern.memorystatus_level: 37").is_none());
    }
}
