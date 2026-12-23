use std::collections::BTreeMap;
use std::env;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use keel::harnesses::{self, HARNESSES};
use serde::Serialize;

use crate::process::Target;

pub const TOOLS: &[&str] = &[
    "git",
    "claude",
    "codex",
    "omnigent",
    "herdr",
    "treehouse",
    "no-mistakes",
    "tailscale",
    "gh",
    "ssh",
    "agy",
    "kiro-cli",
    "firstmate",
    "uv",
    "mlflow",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SwapProcess {
    pub pid: u32,
    pub command: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SwapAttribution {
    pub cause: &'static str,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psi_some_avg10: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_free_percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shmem_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmpfs_tmp_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_swap_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compressor_stored_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub top_processes: Vec<SwapProcess>,
}

#[derive(Debug, Default, Serialize)]
pub struct Metrics {
    pub ram_total_bytes: Option<u64>,
    pub ram_used_bytes: Option<u64>,
    pub swap_used_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_io_quiet: Option<bool>,
    pub free_disk_bytes: Option<u64>,
    pub load_1m: Option<f64>,
    pub cpu_cores: Option<u32>,
    pub active_workers: Option<u32>,
    pub active_worktrees: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_memory_pressure: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_attribution: Option<SwapAttribution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_sample_status: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct System {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub metrics: Metrics,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<BTreeMap<String, Tool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_tools: Option<BTreeMap<String, Tool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Tool {
    pub present: bool,
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_parity: Option<bool>,
}

/// Include the pressure signals used for cold-swap admission, without sampling
/// individual processes or invoking installed tools for their versions.
pub fn local_snapshot(need_worker_count: bool) -> Result<System> {
    read_diagnostic(
        Target::local(),
        if need_worker_count {
            &["--memory"]
        } else {
            &["--memory", "--skip-workers"]
        },
        LOCAL_CHECK_TIMEOUT_S,
        false,
        false,
    )
}

pub fn probe_local(with_tools: bool) -> Result<System> {
    system(Target::local(), with_tools)
}

pub fn probe_host(connection: &crate::schema::Connection) -> Result<System> {
    let target = match connection {
        crate::schema::Connection::Local {} => Target::local(),
        crate::schema::Connection::Ssh { identity } => Target::ssh(identity),
    };
    system(target, false)
}

pub fn local_executable(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|path| {
            path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

// A local inventory or Tailscale backend check should finish within five seconds.
const LOCAL_CHECK_TIMEOUT_S: u64 = 5;

pub fn tailscale_running() -> bool {
    let Some(tool) = local_executable("tailscale") else {
        return false;
    };
    let output = crate::process::bounded_output(
        Command::new(tool).args(["status", "--json"]),
        LOCAL_CHECK_TIMEOUT_S,
    );
    output.is_ok_and(|body| {
        serde_json::from_slice::<serde_json::Value>(&body)
            .is_ok_and(|status| status["BackendState"] == "Running")
    })
}

pub fn tailnet_address(ip: IpAddr) -> bool {
    keel::discover::tailnet_address(ip)
}

fn private_listener_address(ip: IpAddr) -> bool {
    ip.is_loopback()
        || tailnet_address(ip)
        || matches!(ip, IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some_and(|ip| {
            ip.is_loopback() || tailnet_address(ip.into())
        }))
}

fn exposed_listeners(output: &str, macos: bool, ports: &[u16]) -> Result<Vec<String>> {
    let mut exposed = std::collections::BTreeSet::new();
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        if macos && port_is_airplay(line, ports) {
            continue;
        }
        let mut fields = line.split_whitespace();
        let address = if macos {
            if line.starts_with("COMMAND ") {
                continue;
            }
            fields
                .find(|field| *field == "TCP")
                .and_then(|_| fields.next())
        } else {
            // ss -tlnH columns: State, Recv-Q, Send-Q, Local, Peer.
            fields.nth(3)
        };
        let address = address.context("unexpected TCP listener output")?;
        let (host, port) = address
            .rsplit_once(':')
            .context("missing TCP listener port")?;
        let port = port.parse::<u16>().context("invalid TCP listener port")?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let address_without_zone = host
            .split('%')
            .next()
            .context("missing TCP listener address")?;
        if ports.contains(&port)
            && !address_without_zone
                .parse::<IpAddr>()
                .is_ok_and(private_listener_address)
        {
            exposed.insert(address.to_owned());
        }
    }
    Ok(exposed.into_iter().collect())
}

fn port_is_airplay(line: &str, ports: &[u16]) -> bool {
    ports.contains(&5000)
        && matches!(
            line.split_whitespace().next(),
            Some("ControlCe" | "ControlCenter")
        )
        && line.contains("*:5000 (LISTEN)")
}

pub fn local_exposed_listeners(target: Target<'_>, ports: &[u16]) -> Result<Vec<String>> {
    let macos = cfg!(target_os = "macos");
    let (command, args): (&str, &[&str]) = if macos {
        ("lsof", &["-nP", "-iTCP", "-sTCP:LISTEN"])
    } else {
        ("ss", &["-tlnH"])
    };
    // lsof returns 1 for an empty selection. Preserve other failures.
    let mut argv = vec![command];
    argv.extend(args);
    let (status, output) = target.shell_status("exec \"$@\"", &argv, LOCAL_CHECK_TIMEOUT_S)?;
    ensure!(
        status.success() || (macos && status.code() == Some(1) && output.is_empty()),
        "TCP listener inventory failed ({status})"
    );
    exposed_listeners(std::str::from_utf8(&output)?, macos, ports)
}

pub fn system(target: Target<'_>, with_tools: bool) -> Result<System> {
    if with_tools {
        return status(target, None);
    }
    let bytes = target.shell(&SYSTEM_PROBE, &[], 12)?;
    let output = std::str::from_utf8(&bytes).context("probe output is not UTF-8")?;
    parse_system(output, false)
}

pub fn diagnostic(target: Target<'_>, seconds: u64) -> Result<System> {
    let args = if target.is_local() {
        &["--swap-top"][..]
    } else {
        &["--memory"][..]
    };
    read_diagnostic(target, args, seconds, false, true)
}

pub fn status(target: Target<'_>, firstmate_checkout: Option<&str>) -> Result<System> {
    status_with_budget(target, firstmate_checkout, 35, false)
}

pub fn status_with_extra_tools(
    target: Target<'_>,
    firstmate_checkout: Option<&str>,
    extra_tools: &[&str],
) -> Result<System> {
    let mut args = vec!["--status"];
    if let Some(checkout) = firstmate_checkout {
        args.extend(["--firstmate-checkout", checkout]);
    }
    args.extend_from_slice(TOOLS);
    args.push("rex");
    for &tool in extra_tools {
        if !TOOLS.contains(&tool)
            && tool != "rex"
            && !tool.is_empty()
            && !tool.starts_with('-')
            && !tool.contains(['/', '\\'])
            && !tool.chars().any(char::is_control)
            && !args.contains(&tool)
        {
            args.push(tool);
        }
    }
    read_diagnostic_with_extra(target, &args, 35, true, false, extra_tools)
}

pub fn status_with_budget(
    target: Target<'_>,
    firstmate_checkout: Option<&str>,
    seconds: u64,
    detailed: bool,
) -> Result<System> {
    let mut args = vec!["--status"];
    if detailed {
        args.insert(
            0,
            if target.is_local() {
                "--swap-top"
            } else {
                "--memory"
            },
        );
    }
    if let Some(checkout) = firstmate_checkout {
        args.extend(["--firstmate-checkout", checkout]);
    }
    args.extend_from_slice(TOOLS);
    args.push("rex");
    read_diagnostic(target, &args, seconds, true, detailed)
}

fn read_diagnostic(
    target: Target<'_>,
    args: &[&str],
    seconds: u64,
    tools: bool,
    detailed: bool,
) -> Result<System> {
    read_diagnostic_with_extra(target, args, seconds, tools, detailed, &[])
}

fn read_diagnostic_with_extra(
    target: Target<'_>,
    args: &[&str],
    seconds: u64,
    tools: bool,
    detailed: bool,
    extra_tools: &[&str],
) -> Result<System> {
    let limit = Instant::now() + Duration::from_secs(seconds);
    let deadline = target
        .deadline()
        .map_or(limit, |deadline| deadline.min(limit));
    let bytes = target.shell(&SYSTEM_PROBE, args, seconds)?;
    let output = std::str::from_utf8(&bytes).context("probe output is not UTF-8")?;
    if detailed && target.is_local() && output.lines().any(|line| line == "sample_proc\t1") {
        return parse_system_with_sample_and_extra(
            output,
            tools,
            Some(sample_swap(Path::new("/proc"), deadline)),
            extra_tools,
        );
    }
    parse_system_with_sample_and_extra(output, tools, None, extra_tools)
}

fn parse_system(output: &str, with_tools: bool) -> Result<System> {
    parse_system_with_sample_and_extra(output, with_tools, None, &[])
}

#[cfg(test)]
fn parse_system_with_sample(
    output: &str,
    with_tools: bool,
    sample: Option<SwapSample>,
) -> Result<System> {
    parse_system_with_sample_and_extra(output, with_tools, sample, &[])
}

fn parse_system_with_sample_and_extra(
    output: &str,
    with_tools: bool,
    sample: Option<SwapSample>,
    extra_tools: &[&str],
) -> Result<System> {
    let fields: BTreeMap<_, _> = output
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .collect();
    let required = |key| -> Result<String> {
        let value = fields.get(key).copied().unwrap_or_default();
        ensure!(!value.is_empty(), "host probe did not return {key}");
        Ok(value.to_owned())
    };
    let metric = |key| fields.get(key).and_then(|value| value.parse::<u64>().ok());
    let tool = |name: &str| {
        let value = fields.get(name).copied().unwrap_or_default();
        let (present, version) = match value {
            "" => (false, None),
            "present" => (true, None),
            banner
                if name == "rex"
                    && banner
                        .trim_start()
                        .to_ascii_lowercase()
                        .starts_with("error:") =>
            {
                (true, None)
            }
            version => (true, Some(version.to_owned())),
        };
        let (mut commit, origin, manifest_parity) = tool_metadata(name, &fields);
        if name == "firstmate" && commit.is_none() {
            commit = version
                .as_deref()
                .filter(|value| crate::upgrade::valid_sha(value))
                .map(str::to_owned);
        }
        Tool {
            present,
            version,
            commit,
            origin,
            manifest_parity,
        }
    };
    let total = metric("ram_total_bytes").filter(|total| *total > 0);
    let used = metric("ram_used_bytes").filter(|used| total.is_some_and(|total| *used <= total));
    let swap_used_bytes = metric("swap_used_bytes");
    let swap_total_bytes = metric("swap_total_bytes").filter(|total| *total > 0);
    let mut telemetry = SwapTelemetry {
        swap_used: swap_used_bytes,
        psi_some_avg10: fields
            .get("psi_some_avg10")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && (0.0..=100.0).contains(v)),
        memory_free_percent: fields
            .get("memory_free_percent")
            .and_then(|v| v.parse::<u8>().ok())
            .filter(|pct| *pct <= 100),
        shmem_bytes: metric("shmem_bytes"),
        tmpfs_tmp_bytes: metric("tmpfs_tmp_bytes"),
        process_swap_bytes: metric("process_swap_bytes"),
        compressor_stored_bytes: metric("compressor_stored_bytes"),
        top_processes: parse_swap_processes(output),
    };
    let process_sample_status = sample.map(|sample| {
        telemetry.process_swap_bytes = sample.total;
        telemetry.top_processes = sample.top;
        if sample.total.is_some() {
            "complete"
        } else {
            "partial"
        }
    });
    let active_memory_pressure = if let Some(psi) = telemetry.psi_some_avg10 {
        Some(psi >= 10.0)
    } else {
        telemetry.memory_free_percent.map(|free| free <= 15)
    };
    let swap_attribution = classify_swap_attribution(telemetry);
    let tools = with_tools.then(|| {
        TOOLS
            .iter()
            .map(|&name| (name.to_owned(), tool(name)))
            .collect()
    });
    let extra_tools_map = with_tools.then(|| {
        let mut map = BTreeMap::from([("rex".to_owned(), tool("rex"))]);
        for &name in extra_tools {
            if !TOOLS.contains(&name) && name != "rex" {
                map.insert(name.to_owned(), tool(name));
            }
        }
        map
    });
    Ok(System {
        hostname: required("hostname")?,
        os: required("os")?,
        arch: required("arch")?,
        metrics: Metrics {
            ram_total_bytes: total,
            ram_used_bytes: used,
            swap_used_bytes,
            swap_total_bytes,
            swap_io_quiet: fields.get("swap_io_quiet").and_then(|v| match *v {
                "0" => Some(false),
                "1" => Some(true),
                _ => None,
            }),
            free_disk_bytes: metric("free_disk_bytes"),
            load_1m: fields
                .get("load_1m")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0),
            cpu_cores: metric("cpu_cores")
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0),
            active_workers: metric("active_workers").and_then(|v| u32::try_from(v).ok()),
            active_worktrees: None,
            active_memory_pressure,
            swap_attribution,
            process_sample_status,
        },
        tools,
        extra_tools: extra_tools_map,
        tailscale: fields
            .get("tailscale_status")
            .map(|value| (*value).to_owned()),
    })
}

fn parse_size_token(token: &str) -> Option<u64> {
    let trimmed = token.trim().trim_end_matches(['+', '-']);
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed.as_bytes().last().copied()?;
    let (number, scale) = match last {
        b'B' | b'b' => (&trimmed[..trimmed.len() - 1], 1.0_f64),
        b'K' | b'k' => (&trimmed[..trimmed.len() - 1], 1024.0_f64),
        b'M' | b'm' => (&trimmed[..trimmed.len() - 1], 1024.0_f64 * 1024.0),
        b'G' | b'g' => (&trimmed[..trimmed.len() - 1], 1024.0_f64 * 1024.0 * 1024.0),
        b'T' | b't' => (
            &trimmed[..trimmed.len() - 1],
            1024.0_f64 * 1024.0 * 1024.0 * 1024.0,
        ),
        b'0'..=b'9' => (trimmed, 1.0_f64),
        _ => return None,
    };
    let value = number.parse::<f64>().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let scaled = value * scale;
    if !scaled.is_finite() || scaled > u64::MAX as f64 {
        return None;
    }
    Some(scaled.round() as u64)
}

fn sanitize_command(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect()
}

fn parse_swap_processes(output: &str) -> Vec<SwapProcess> {
    let mut rows = Vec::new();
    for line in output.lines() {
        let mut parts = line.splitn(4, '\t');
        let Some(kind) = parts.next() else {
            continue;
        };
        if kind != "swap_proc" && kind != "swap_proc_raw" {
            continue;
        }
        let (Some(pid_s), Some(size_s), Some(cmd_s)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(pid) = pid_s.trim().parse::<u32>() else {
            continue;
        };
        let min_bytes = if kind == "swap_proc_raw" {
            64 * crate::schema::MIB
        } else {
            crate::schema::MIB
        };
        let Some(bytes) = parse_size_token(size_s).filter(|bytes| *bytes >= min_bytes) else {
            continue;
        };
        let command = sanitize_command(cmd_s);
        if command.is_empty() {
            continue;
        }
        rows.push(SwapProcess {
            pid,
            command,
            bytes,
        });
    }
    rows.sort_by(|left, right| {
        right
            .bytes
            .cmp(&left.bytes)
            .then_with(|| left.pid.cmp(&right.pid))
    });
    rows.truncate(5);
    rows
}

const PROCESS_SAMPLE_LIMIT: usize = 64;
const PROC_ENTRY_LIMIT: usize = 512;
const STATUS_BYTES: usize = 8 * 1024;

#[derive(Default)]
struct SwapSample {
    total: Option<u64>,
    top: Vec<SwapProcess>,
}

fn sample_swap(root: &Path, deadline: Instant) -> SwapSample {
    let Ok(entries) = std::fs::read_dir(root) else {
        return SwapSample::default();
    };
    let mut sample = SwapSample::default();
    let mut complete = true;
    let mut total = 0_u64;
    let mut count = 0;
    for (index, entry) in entries.enumerate() {
        if index == PROC_ENTRY_LIMIT || Instant::now() >= deadline {
            complete = false;
            break;
        }
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if count == PROCESS_SAMPLE_LIMIT {
            complete = false;
            break;
        }
        count += 1;
        let record = read_swap_record(&entry.path().join("status"), pid);
        let Some(record) = record else {
            complete = false;
            continue;
        };
        total = total.saturating_add(record.bytes);
        if record.bytes >= crate::schema::MIB {
            sample.top.push(record);
        }
    }
    sample
        .top
        .sort_by_key(|row| (std::cmp::Reverse(row.bytes), row.pid));
    sample.top.truncate(5);
    sample.total = (complete && count > 0).then_some(total);
    sample
}

fn read_swap_record(path: &Path, pid: u32) -> Option<SwapProcess> {
    let file =
        crate::input::open_regular(path, std::fs::OpenOptions::new().read(true), false).ok()?;
    let bytes = crate::input::read_bounded(file, STATUS_BYTES).ok()?;
    if bytes.len() > STATUS_BYTES || !bytes.ends_with(b"\n") {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let field = |name| {
        text.lines()
            .find_map(|line| line.strip_prefix(name).map(str::trim))
    };
    if field("Pid:")?.parse::<u32>().ok()? != pid {
        return None;
    }
    let swap = field("VmSwap:")?.split_whitespace().collect::<Vec<_>>();
    let [kib, "kB"] = swap.as_slice() else {
        return None;
    };
    let bytes = kib.parse::<u64>().ok()?.checked_mul(1024)?;
    let command = sanitize_command(field("Name:")?);
    Some(SwapProcess {
        pid,
        command,
        bytes,
    })
}

fn format_bytes_human(bytes: u64) -> String {
    if bytes >= crate::schema::GIB {
        format!("{:.2} GiB", bytes as f64 / crate::schema::GIB as f64)
    } else {
        format!("{} MiB", bytes / crate::schema::MIB)
    }
}

struct SwapTelemetry {
    swap_used: Option<u64>,
    psi_some_avg10: Option<f64>,
    memory_free_percent: Option<u8>,
    shmem_bytes: Option<u64>,
    tmpfs_tmp_bytes: Option<u64>,
    process_swap_bytes: Option<u64>,
    compressor_stored_bytes: Option<u64>,
    top_processes: Vec<SwapProcess>,
}

fn classify_swap_attribution(telemetry: SwapTelemetry) -> Option<SwapAttribution> {
    let SwapTelemetry {
        swap_used,
        psi_some_avg10,
        memory_free_percent,
        shmem_bytes,
        tmpfs_tmp_bytes,
        process_swap_bytes,
        compressor_stored_bytes,
        top_processes,
    } = telemetry;
    if psi_some_avg10.is_none()
        && memory_free_percent.is_none()
        && shmem_bytes.is_none()
        && tmpfs_tmp_bytes.is_none()
        && process_swap_bytes.is_none()
        && compressor_stored_bytes.is_none()
        && top_processes.is_empty()
    {
        return None;
    }
    let top_summary = || -> String {
        top_processes
            .iter()
            .take(2)
            .map(|proc| {
                format!(
                    "{} (PID {}, {})",
                    proc.command,
                    proc.pid,
                    format_bytes_human(proc.bytes)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (cause, summary) = if psi_some_avg10.is_some_and(|psi| psi >= 10.0)
        || memory_free_percent.is_some_and(|pct| pct <= 15)
    {
        let pressure = match (psi_some_avg10, memory_free_percent) {
            (Some(psi), _) if psi >= 10.0 => {
                format!("Active memory pressure (PSI avg10 {psi:.2}%)")
            }
            (_, Some(free)) => format!("Active memory pressure ({free}% free)"),
            _ => "Active memory pressure".into(),
        };
        let top = top_summary();
        let detail = if top.is_empty() {
            pressure
        } else {
            format!("{pressure}; sampled holders: {top}")
        };
        let detail = if swap_used.is_none() {
            format!("{detail}; swap usage unknown")
        } else {
            detail
        };
        ("active_pressure", detail)
    } else if swap_used.is_none() {
        ("unknown", "Swap usage unknown".into())
    } else if psi_some_avg10.is_none()
        && memory_free_percent.is_none()
        && swap_used.is_some_and(|swap| swap < 256 * crate::schema::MIB)
    {
        (
            "unknown",
            "Active memory pressure could not be measured".into(),
        )
    } else if let Some(swap) = swap_used.filter(|swap| *swap < 256 * crate::schema::MIB) {
        let detail = match (psi_some_avg10, memory_free_percent) {
            (Some(psi), _) => format!(
                "Swap is low ({}); memory PSI avg10 {psi:.2}%",
                format_bytes_human(swap)
            ),
            (_, Some(free)) => format!(
                "Swap is low ({}); system memory {free}% free",
                format_bytes_human(swap)
            ),
            (None, None) => format!("Swap is low ({})", format_bytes_human(swap)),
        };
        ("normal", detail)
    } else if let Some(tmpfs) = tmpfs_tmp_bytes
        && tmpfs >= 512 * crate::schema::MIB
        && let (Some(swap), Some(proc_swap)) = (swap_used, process_swap_bytes)
        && { proc_swap.saturating_mul(4) < swap || proc_swap < 256 * crate::schema::MIB }
    {
        let psi_note =
            psi_some_avg10.map_or_else(String::new, |psi| format!("; memory PSI avg10 {psi:.2}%"));
        (
            "tmpfs_bloat",
            format!(
                "/tmp tmpfs holds {} while process VmSwap is {}{psi_note}",
                format_bytes_human(tmpfs),
                format_bytes_human(proc_swap)
            ),
        )
    } else if (psi_some_avg10.is_some() || memory_free_percent.is_some())
        && (!top_processes.is_empty()
            || compressor_stored_bytes.is_some()
            || process_swap_bytes.is_some_and(|bytes| bytes > 0))
    {
        let baseline = match (psi_some_avg10, memory_free_percent) {
            (Some(psi), _) => format!("Low active pressure (PSI avg10 {psi:.2}%)"),
            (None, Some(free)) => format!("Low active pressure ({free}% free)"),
            (None, None) => "Cold compressed or swapped pages".into(),
        };
        let top = top_summary();
        let detail = if !top.is_empty() {
            format!("{baseline}; sampled holders: {top}")
        } else if let Some(stored) = compressor_stored_bytes {
            format!(
                "{baseline}; compressor holds {}",
                format_bytes_human(stored)
            )
        } else {
            baseline
        };
        ("cold_process_swap", detail)
    } else {
        (
            "unknown",
            format!(
                "Swap is {} without process or tmpfs attribution",
                swap_used.map_or_else(|| "unknown".into(), format_bytes_human)
            ),
        )
    };
    Some(SwapAttribution {
        cause,
        summary,
        psi_some_avg10,
        memory_free_percent,
        shmem_bytes,
        tmpfs_tmp_bytes,
        process_swap_bytes,
        compressor_stored_bytes,
        top_processes,
    })
}

fn tool_metadata(
    name: &str,
    fields: &BTreeMap<&str, &str>,
) -> (Option<String>, Option<String>, Option<bool>) {
    let mut commit = None;
    let mut origin = None;
    let mut manifest_parity = None;

    let commit_key = format!("{name}_commit");
    if let Some(&value) = fields.get(commit_key.as_str()) {
        if crate::upgrade::valid_sha(value) {
            commit = Some(value.to_owned());
        } else if let Ok(receipt) = serde_json::from_str::<serde_json::Value>(value) {
            let current = receipt["status"] == "current";
            if current {
                commit = receipt["first"]["commit"]
                    .as_str()
                    .or_else(|| receipt["commit"].as_str())
                    .filter(|sha| crate::upgrade::valid_sha(sha))
                    .map(str::to_owned);
            }
            origin = receipt["first"]["source_url"]
                .as_str()
                .or_else(|| receipt["first"]["origin"].as_str())
                .or_else(|| receipt["source_url"].as_str())
                .or_else(|| receipt["origin"].as_str())
                .filter(|val| !val.trim().is_empty())
                .map(str::to_owned);
            manifest_parity = receipt["manifest_parity"]
                .as_bool()
                .or_else(|| receipt["first"]["manifest_parity"].as_bool())
                .or_else(|| receipt["hotfix"].as_bool().map(|hotfix| !hotfix))
                .or_else(|| {
                    receipt["status"]
                        .as_str()
                        .filter(|status| *status == "unmanaged_hotfix" || *status == "hotfix")
                        .map(|_| false)
                });
        }
    }

    let origin_key = format!("{name}_origin");
    let source_key = format!("{name}_source");
    if let Some(&value) = fields
        .get(origin_key.as_str())
        .or_else(|| fields.get(source_key.as_str()))
        && !value.trim().is_empty()
    {
        origin = Some(value.trim().to_owned());
    }

    let parity_key = format!("{name}_manifest_parity");
    if let Some(&value) = fields.get(parity_key.as_str()) {
        match value.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "ok" => manifest_parity = Some(true),
            "false" | "0" | "mismatch" | "fail" => manifest_parity = Some(false),
            _ => {}
        }
    }
    let hotfix_key = format!("{name}_hotfix");
    if let Some(&value) = fields.get(hotfix_key.as_str()) {
        match value.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => manifest_parity = Some(false),
            "false" | "0" | "no" => manifest_parity = Some(true),
            _ => {}
        }
    }

    (commit, origin, manifest_parity)
}

// Share the inventory search order with session backend discovery.
macro_rules! tool_paths {
    () => { r#"
  # Append standard user/system tool directories so non-interactive SSH probes
  # find user-installed CLIs without overriding explicit PATH fixtures.
  for extra_dir in "${HOME:-}/.local/bin" "${HOME:-}/.cargo/bin" /opt/homebrew/bin /usr/local/bin; do
    if [ -d "$extra_dir" ]; then
      case ":$PATH:" in
        *":$extra_dir:"*) ;;
        *) PATH="$PATH:$extra_dir" ;;
      esac
    fi
  done
"# };
}
pub(crate) use tool_paths;

/// The host probe with worker names and helper rules filled in from the harness
/// registry. Registry tests keep every inserted word safe inside single quotes.
static SYSTEM_PROBE: LazyLock<String> = LazyLock::new(|| {
    let names = harnesses::process_names().collect::<Vec<_>>().join(" ");
    let rules: String = HARNESSES
        .iter()
        .filter_map(|harness| Some((harness, harness.daemon.as_ref()?)))
        .map(|(harness, rule)| {
            format!(
                "{}) subcommands='{}'; value_flags='{}' ;;\n",
                harness.processes.join("|"),
                rule.subcommands.join(" "),
                rule.value_flags.join(" ")
            )
        })
        .collect();
    SYSTEM_PROBE_TEMPLATE
        .replace("@KEEL_WORKER_NAMES@", &names)
        .replace("@KEEL_DAEMON_RULES@", &rules)
});

// Use the same probes locally and over SSH. Leave failed measurements empty.
const SYSTEM_PROBE_TEMPLATE: &str = concat!(
    r#"
set -eu
swap_top=
memory=
case "${1:-}" in
  --swap-top) swap_top=1; memory=1; shift ;;
  --memory) memory=1; shift ;;
esac
count_workers=1
if [ "${1:-}" = --skip-workers ]; then count_workers=; shift; fi
top_pid=
swap_window=
psi_quiet() {
  awk '/^some / {
    for (i = 1; i <= NF; i++) if ($i == "avg10=0.00") found = 1
  } END { exit !found }' /proc/pressure/memory 2>/dev/null
}
swap_pages() {
  awk '$1 == "pswpin" { pin = $2 } $1 == "pswpout" { pout = $2 }
    END { if (pin ~ /^[0-9]+$/ && pout ~ /^[0-9]+$/) print pin ":" pout }
  ' /proc/vmstat 2>/dev/null
}
# Only inventory needs a temporary workspace. The memory-only path stays read-only.
if [ "$#" -gt 0 ]; then
  probe_dir=$(mktemp -d) || exit 1
  trap 'rm -rf -- "$probe_dir"' EXIT
fi
os=$(uname -s)
printf 'os\t%s\narch\t%s\nhostname\t%s\n' "$os" "$(uname -m)" "$(hostname)"

case "$os" in
  Linux)
    awk 'NR == 1 { print "load_1m\t" $1 }' /proc/loadavg || :
    cores=$(nproc 2>/dev/null) || cores=
    [ -z "$cores" ] || printf 'cpu_cores\t%s\n' "$cores"
    mem_out=$(awk '
      $1 == "MemTotal:"     { total = $2; have_total = 1 }
      $1 == "MemAvailable:" { available = $2; have_mem = 1 }
      $1 == "SwapTotal:"    { swap = $2; have_swap = 1 }
      $1 == "SwapFree:"     { swap_free = $2; have_free = 1 }
      $1 == "Shmem:"        { shmem = $2; have_shmem = 1 }
      END {
        if (have_total) printf "ram_total_bytes\t%.0f\n", total * 1024
        if (have_total && have_mem && total >= available)
          printf "ram_used_bytes\t%.0f\n", (total - available) * 1024
        if (have_swap && have_free && swap >= swap_free)
          printf "swap_used_bytes\t%.0f\n", (swap - swap_free) * 1024
        if (have_swap && swap > 0)
          printf "swap_total_bytes\t%.0f\n", swap * 1024
        if (have_shmem) printf "shmem_bytes\t%.0f\n", shmem * 1024
      }' /proc/meminfo 2>/dev/null) || mem_out=
    [ -z "$mem_out" ] || printf '%s\n' "$mem_out"
    awk 'NR == 1 && /^some / {
      for (i = 1; i <= NF; i++) if ($i ~ /^avg10=/) {
        sub(/^avg10=/, "", $i); printf "psi_some_avg10\t%s\n", $i
      }
    }' /proc/pressure/memory 2>/dev/null || :
    # Compare real swap-in/out counters only for a detailed inventory, when a
    # fixed partition is at 85%+ and native PSI is explicitly quiet. The window
    # overlaps the inventory below, so admission probes never pay for it.
    if [ -n "$memory" ] && [ "$#" -gt 0 ] &&
      printf '%s\n' "$mem_out" | awk -F '\t' '
      $1 == "swap_used_bytes" { used = $2 }
      $1 == "swap_total_bytes" { total = $2 }
      END { exit !(total > 0 && used * 100 >= total * 85) }' && psi_quiet; then
      swap_before=$(swap_pages) || swap_before=
      if [ -n "$swap_before" ]; then
        sleep 1 >/dev/null 2>&1 &
        swap_window=$!
      fi
    fi
    if [ -n "$memory" ]; then
      df -PkT /tmp 2>/dev/null | awk 'NR == 2 && $2 == "tmpfs" && $4 ~ /^[0-9]+$/ { printf "tmpfs_tmp_bytes\t%.0f\n", $4 * 1024 }' || :
    fi
    if [ -n "$swap_top" ] && printf '%s\n' "$mem_out" |
      awk -F '\t' '$1 == "swap_used_bytes" && $2 > 0 { found = 1 } END { exit !found }'; then
      printf 'sample_proc\t1\n'
    fi
    ;;
  Darwin)
    /usr/sbin/sysctl -n vm.loadavg 2>/dev/null | awk '{ gsub(/[{}]/, ""); print "load_1m\t" $1 }' || :
    cores=$(/usr/sbin/sysctl -n hw.ncpu 2>/dev/null) || cores=
    [ -z "$cores" ] || printf 'cpu_cores\t%s\n' "$cores"
    total=$(/usr/sbin/sysctl -n hw.memsize) || total=$(
      /usr/sbin/system_profiler SPHardwareDataType | awk '
        $1 == "Memory:" && $3 == "GB" { printf "%.0f", $2 * (1024 ^ 3) }
      '
    )
    printf 'ram_total_bytes\t%s\n' "$total"
    # Estimate used memory from reclaimable pages. Cached file-backed pages
    # and inactive pages overlap, so only count one of those pools.
    /usr/bin/vm_stat | awk -v total="$total" '
      NR == 1 { page = $8 }
      /^Pages free:/ { free = $NF; have_free = 1 }
      /^Pages inactive:/ { inactive = $NF; have_inactive = 1 }
      /^Pages speculative:/ { speculative = $NF; have_speculative = 1 }
      /^Pages stored in compressor:/ { stored = $NF; have_stored = 1 }
      END {
        if (total > 0 && page > 0 && have_free && have_inactive && have_speculative)
          printf "ram_used_bytes\t%.0f\n", total - (free + inactive + speculative) * page
        if (page > 0 && have_stored)
          printf "compressor_stored_bytes\t%.0f\n", stored * page
      }'
    /usr/bin/memory_pressure -Q 2>/dev/null | awk '/System-wide memory free percentage:/ {
      gsub(/%/, "", $NF);
      if ($NF ~ /^[0-9]+$/) print "memory_free_percent\t" $NF
    }' || :
    swap_used=$(/usr/sbin/sysctl -n vm.swapusage 2>/dev/null | awk '
      { for (i = 1; i < NF - 1; i++) if ($i == "used" && $(i+1) == "=") {
          value = $(i+2); unit = substr(value, length(value), 1)
          if (unit == "K" || unit == "M" || unit == "G" || unit == "T") {
            power = index("KMGT", unit)
            printf "%.0f", (value + 0) * (1024 ^ power)
          }
        }
      }') || swap_used=
    [ -z "$swap_used" ] || printf 'swap_used_bytes\t%s\n' "$swap_used"
    if [ -n "$swap_top" ] && [ "${swap_used:-0}" -ge 536870912 ] 2>/dev/null; then
      swap_sample() {
        /usr/bin/top -l 1 -o mem -n 8 -stats pid,cmprs,command 2>/dev/null | head -c 65536 | awk '
          /^PID[[:space:]]+CMPRS/ { seen = 1; next }
          seen && /^[[:space:]]*[0-9]+[[:space:]]+/ && count < 8 {
            pid = $1; cmprs = $2;
            sub(/^[[:space:]]*[0-9]+[[:space:]]+[^[:space:]]+[[:space:]]+/, "");
            sub(/[[:space:]]+$/, "");
            if (length($0) > 0) {
              printf "swap_proc_raw\t%s\t%s\t%s\n", pid, cmprs, $0;
              count++;
            }
          }' || :
      }
      if [ "$#" -gt 0 ]; then
        swap_sample >"$probe_dir/swap.rows" &
        top_pid=$!
      else
        swap_sample
      fi
    fi
    ;;
esac
# Match is_codex_daemon in workers_probe.py. Unreadable arguments count as a worker.
# Linux keeps argument boundaries in /proc. Darwin ps joins arguments with spaces,
# so a prompt that starts with a helper subcommand looks like that helper there.
is_harness_daemon() {
  subcommands=
  value_flags=
  case "$2" in
    @KEEL_DAEMON_RULES@
  esac
  [ -n "$subcommands" ] || return 1
  if [ -r "/proc/$1/cmdline" ]; then
    head -c 4096 "/proc/$1/cmdline" 2>/dev/null | tr '\n\000' ' \n'
  else
    ps -ww -p "$1" -o args= 2>/dev/null | head -c 4096 | tr -s ' ' '\n'
  fi | LC_ALL=C awk -v subcommands="$subcommands" -v value_flags="$value_flags" '
    BEGIN {
      n = split(subcommands, words, " "); for (i = 1; i <= n; i++) helper[words[i]] = 1
      n = split(value_flags, words, " "); for (i = 1; i <= n; i++) takes_value[words[i]] = 1
    }
    $0 == "" { next }
    !argv0 { argv0 = 1; next }
    skip { skip = 0; next }
    !end && $0 == "--" { end = 1; next }
    !end && /^-/ { skip = ($0 in takes_value); next }
    { found = ($0 in helper); exit }
    END { exit !found }'
}
if [ -n "$count_workers" ] && command -v ps >/dev/null 2>&1; then
  # The final line carries ps status so a failed or partial listing cannot report spare slots.
  workers=$({ ps -axo pid=,comm= 2>/dev/null && echo complete || echo failed; } | LC_ALL=C awk -v names='@KEEL_WORKER_NAMES@' '
    BEGIN { n = split(names, words, " "); for (i = 1; i <= n; i++) worker[words[i]] = 1 }
    { last = $0 }
    /^ *[0-9]+ / {
      pid = $1
      sub(/^ *[0-9]+ +/, "")
      sub(/^.*\//, "")
      if ($0 in worker) rows = rows " " pid ":" $0
    }
    END { if (NR > 1 && last == "complete") print "complete" rows }') || workers=
  if [ -n "$workers" ]; then
    active=0
    for worker in ${workers#complete}; do
      is_harness_daemon "${worker%%:*}" "${worker#*:}" || active=$((active + 1))
    done
    printf 'active_workers\t%s\n' "$active"
  fi
fi

df -Pk "${HOME:-/}" | awk 'NR == 2 && $4 ~ /^[0-9]+$/ { printf "free_disk_bytes\t%.0f\n", $4 * 1024 }'

if [ "$#" -gt 0 ]; then
"#,
    tool_paths!(),
    r#"
  if command -v tailscale >/dev/null 2>&1; then
    # Version goes to the tool table. Only the backend state leaves this probe.
    state=$(tailscale status --json 2>/dev/null | awk -F '"' '$2 == "BackendState" && !seen++ {print $4}')
    printf 'tailscale_status\t%s\n' "${state:-unavailable}"
  else
    printf 'tailscale_status\tmissing\n'
  fi
fi
status_probe=
firstmate_checkout=
if [ "${1:-}" = --status ]; then
  status_probe=1
  shift
fi
if [ "${1:-}" = --firstmate-checkout ]; then
  firstmate_checkout=$2
  shift 2
fi
# Detailed status shares three seconds with memory sampling and row output.
if [ -n "$memory" ]; then
  readonly version_timeout_seconds=1
else
  readonly version_timeout_seconds=2
fi
# Cap output before writing it. A grandchild can inherit the pipe, so the
# watchdog must bound the reader as well as the version command.
version_probe() {
  stderr_only=
  if [ "$1" = --stderr ]; then stderr_only=1; shift; fi
  probe_file="$probe_dir/$tool.version"
  mkfifo "$probe_file.pipe" || return 0
  head -c 257 <"$probe_file.pipe" >"$probe_file" &
  reader_pid=$!
  if [ -n "$stderr_only" ]; then
    HOME="$probe_dir" "$@" >/dev/null 2>"$probe_file.pipe" &
  else
    HOME="$probe_dir" "$@" >"$probe_file.pipe" 2>&1 &
  fi
  probe_pid=$!
  (
    sleep "$version_timeout_seconds"
    : > "$probe_file.timedout"
    kill "$probe_pid" "$reader_pid" 2>/dev/null || :
  ) >/dev/null 2>&1 &
  watchdog_pid=$!
  wait "$probe_pid" 2>/dev/null || :
  wait "$reader_pid" 2>/dev/null || :
  kill "$watchdog_pid" 2>/dev/null || :
  wait "$watchdog_pid" 2>/dev/null || :
  if [ ! -e "$probe_file.timedout" ]; then cat "$probe_file"; fi
}
tool_reading() {
  if [ "$tool" = firstmate ]; then
    fm_dir=
    if [ -n "$firstmate_checkout" ]; then
      case "$firstmate_checkout" in
        '~/'*) fm_dir="${HOME:?}/${firstmate_checkout#\~/}" ;;
        *) fm_dir=$firstmate_checkout ;;
      esac
    elif [ -n "${HOME:-}" ] && [ -x "$HOME/workspace/firstmate/bin/fm-spawn.sh" ]; then
      fm_dir="$HOME/workspace/firstmate"
    elif command -v fm-spawn.sh >/dev/null 2>&1; then
      fm_bin=$(command -v fm-spawn.sh)
      fm_dir=${fm_bin%/bin/fm-spawn.sh}
    elif ! command -v firstmate >/dev/null 2>&1; then
      return 0
    fi
    version=
    if [ -n "$fm_dir" ] && [ -e "$fm_dir/.git" ] && command -v git >/dev/null 2>&1; then
      version=$(git -C "$fm_dir" rev-parse --verify HEAD 2>/dev/null | head -c 41)
    fi
    printf 'firstmate\t%s\n' "${version:-present}"
    return 0
  fi
  tool_bin=$(command -v "$tool" 2>/dev/null) || tool_bin=
  if [ -z "$tool_bin" ] && [ "$tool" = mlflow ]; then
    for candidate in "${HOME:-}/.agents/state/observation/serve/runtime/.venv/bin/mlflow" /var/lib/agentkit-observe/observation/serve/runtime/.venv/bin/mlflow; do
      if [ -x "$candidate" ] && [ ! -L "$candidate" ]; then tool_bin=$candidate; break; fi
    done
  fi
  if [ -z "$tool_bin" ]; then
    return 0
  fi
  case "$tool" in
    tailscale) version=$(version_probe "$tool_bin" version | awk 'NF && !seen++ {print substr($0, 1, 240)}') ;;
    # A version check must not initialize a harness profile during a dry run.
    codex) version=$(version_probe env CODEX_HOME=/dev/null "$tool_bin" --version | awk '/^codex-cli / {print substr($0, 1, 240); exit}') ;;
    # OpenSSH writes its banner to stderr. Bound the input before parsing
    # and emit only the version token from a complete first line.
    ssh) version=$(version_probe --stderr "$tool_bin" -V | awk '
      NR == 1 && length($0) <= 256 &&
      match($0, /^OpenSSH_[0-9][0-9]*[.][0-9][0-9]*(p[0-9][0-9]*)?([,[:blank:]]|$)/) {
        token = substr($0, 1, RLENGTH)
        sub(/[,[:blank:]]$/, "", token)
        if (length(token) <= 32) print token
      }
      { exit }
    ') ;;
    *) version=$(version_probe "$tool_bin" --version | awk 'NF && !seen++ {print substr($0, 1, 240)}') ;;
  esac
  printf '%s\t%s\n' "$tool" "${version:-present}"
  if [ -n "$status_probe" ]; then
    if [ -d "/opt/$tool/current" ]; then
      if [ -f "/opt/$tool/current/commit" ]; then
        printf '%s_commit\t%s\n' "$tool" "$(head -c 41 "/opt/$tool/current/commit")"
      fi
      if [ -f "/opt/$tool/current/origin" ]; then
        printf '%s_origin\t%s\n' "$tool" "$(head -c 512 "/opt/$tool/current/origin" | tr -d '\r\n')"
      fi
      if [ -f "/opt/$tool/current/hotfix" ]; then
        printf '%s_hotfix\t%s\n' "$tool" "$(head -c 16 "/opt/$tool/current/hotfix" | tr -d '\r\n')"
      fi
      if [ -f "/opt/$tool/current/manifest_parity" ]; then
        printf '%s_manifest_parity\t%s\n' "$tool" "$(head -c 16 "/opt/$tool/current/manifest_parity" | tr -d '\r\n')"
      fi
    fi
    if [ -n "${HOME:-}" ] && [ -f "$HOME/.local/state/keel/origins/$tool" ] && [ ! -L "$HOME/.local/state/keel/origins/$tool" ]; then
      printf '%s_origin\t%s\n' "$tool" "$(head -c 512 "$HOME/.local/state/keel/origins/$tool" | tr -d '\r\n')"
    fi
    if [ "$tool" = omnigent ] && [ "$os" = Darwin ] && command -v agent-kit >/dev/null 2>&1 && [ -n "${HOME:-}" ] && [ -d "$HOME/.agents/state/observation" ]; then
      receipt=$(agent-kit observe --state-dir "$HOME/.agents/state/observation" serve cli-link --check --json 2>/dev/null | head -c 65536 | tr -d '\r\n')
      [ -z "$receipt" ] || printf 'omnigent_commit\t%s\n' "$receipt"
    fi
  fi
}
# A subshell keeps batch waits independent of Darwin attribution. Reserve
# one of the four slots for top and drain rows in their original order.
if [ "$#" -gt 0 ]; then
  (
    slots=4
    if [ -n "$top_pid" ]; then slots=3; fi
    batch=0
    for tool do
      tool_reading >"$probe_dir/$tool.row" &
      batch=$((batch + 1))
      if [ "$batch" -eq "$slots" ]; then
        wait
        batch=0
      fi
    done
    wait
  )
  if [ -n "$top_pid" ]; then
    wait "$top_pid" || :
    cat "$probe_dir/swap.rows"
  fi
  # Missing or reset counters omit the reading. They never mean quiet.
  if [ -n "$swap_window" ] && wait "$swap_window"; then
    swap_after=$(swap_pages) || swap_after=
    if [ -n "$swap_after" ] && psi_quiet; then
      printf '%s:%s\n' "$swap_before" "$swap_after" | awk -F ':' '
        $3 + 0 >= $1 + 0 && $4 + 0 >= $2 + 0 {
          printf "swap_io_quiet\t%d\n", ($1 == $3 && $2 == $4)
        }'
    fi
  fi
  for tool do cat "$probe_dir/$tool.row"; done
fi
"#
);

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Run the real counter over a fixture process listing. Small fixture PIDs
    /// move above the Linux PID limit so `/proc` cannot describe a real process.
    pub(crate) fn count_workers(listing: &str, args: &str, status: &str) -> Result<Option<u32>> {
        let listing: String = listing
            .lines()
            .map(|line| {
                let (pid, comm) = line.trim_start().split_once(' ').unwrap_or((line, ""));
                let pid = pid.parse::<u32>().unwrap_or_default();
                let pid = if pid < 100 { 99_999_900 + pid } else { pid };
                format!("{pid} {comm}\n")
            })
            .collect();
        let script = format!(
            r#"listing=$1; args=$2; status=$3; shift 3
ps() {{
  case "$*" in
    *args=*) printf '%s\n' "$args" ;;
    *) printf '%s' "$listing"; return "$status" ;;
  esac
}}
{}"#,
            *SYSTEM_PROBE
        );
        let bytes = Target::local().shell(&script, &[&listing, args, status], 12)?;
        Ok(parse_system(std::str::from_utf8(&bytes)?, false)?
            .metrics
            .active_workers)
    }

    #[test]
    fn listener_parsers_check_only_the_local_managed_socket() -> Result<()> {
        for (host, exposed) in [
            ("*", true),
            ("0.0.0.0", true),
            ("[::]", true),
            ("192.0.2.7", true),
            ("100.128.0.1", true),
            ("127.0.0.1", false),
            ("[::1]", false),
            ("100.64.0.1", false),
        ] {
            let ss = format!("LISTEN 0 128 {host}:5000 *:*\nLISTEN 0 128 *:9000 *:*\n");
            let lsof = format!(
                "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\nkeeper 1 operator 3u IPv6 1 0t0 TCP {host}:5000 (LISTEN)\n"
            );
            for (output, macos) in [(ss.as_str(), false), (lsof.as_str(), true)] {
                assert_eq!(
                    !exposed_listeners(output, macos, &[5000, 7420])?.is_empty(),
                    exposed
                );
            }
        }
        assert!(exposed_listeners("unexpected tool output", false, &[5000]).is_err());
        assert!(
            exposed_listeners(
                "ControlCenter 1 operator 3u IPv6 1 0t0 TCP *:5000 (LISTEN)\n",
                true,
                &[5000]
            )?
            .is_empty()
        );
        assert!(
            exposed_listeners(
                "ControlCe 1 operator 3u IPv6 1 0t0 TCP *:5000 (LISTEN)\n",
                true,
                &[5000]
            )?
            .is_empty()
        );
        assert_eq!(exposed_listeners("mlflow 1 operator 3u IPv6 1 0t0 TCP *:5000 (LISTEN)\npython 2 operator 3u IPv6 1 0t0 TCP *:5000 (LISTEN)\n", true, &[5000])?.len(), 1);
        Ok(())
    }

    #[test]
    fn ssh_version_accepts_only_a_bounded_first_stderr_token() -> Result<()> {
        let script = format!(
            r#"banner=$1
shift
ssh() {{
  printf 'OpenSSH_77.7\n'
  printf '%s' "$banner" >&2
}}
{}"#,
            *SYSTEM_PROBE
        );
        let oversized = format!("OpenSSH_9.9p2, {}\n", "x".repeat(257));
        for (banner, expected) in [
            (
                "OpenSSH_9.9p2, LibreSSL 3.3.6\nignored",
                Some("OpenSSH_9.9p2"),
            ),
            ("OpenSSH_8.9p1 Ubuntu-3\n", Some("OpenSSH_8.9p1")),
            ("OpenSSH_10.0\n", Some("OpenSSH_10.0")),
            ("diagnostic\nOpenSSH_9.9p2\n", None),
            ("OpenSSH_9.9p2/private/location\n", None),
            (&oversized, None),
        ] {
            let output = Target::local().shell(&script, &[banner, "ssh"], 12)?;
            let report = parse_system(std::str::from_utf8(&output)?, true)?;
            let tools = report.tools.context("expected tool inventory")?;
            assert!(tools["ssh"].present);
            assert_eq!(tools["ssh"].version.as_deref(), expected);
        }
        Ok(())
    }

    #[test]
    fn firstmate_checkout_and_user_local_bin_are_detected() -> Result<()> {
        let script = format!(
            r#"tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/.local/bin" "$tmp/workspace/firstmate/bin"
cat > "$tmp/.local/bin/codex" <<'EOF'
#!/bin/sh
mkdir -p "$HOME/.cache/tool"
printf 'codex-cli 0.99.0\n'
EOF
cat > "$tmp/workspace/firstmate/bin/fm-spawn.sh" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod +x "$tmp/.local/bin/codex" "$tmp/workspace/firstmate/bin/fm-spawn.sh"
HOME="$tmp"
PATH="/usr/bin:/bin"
export HOME PATH
(
{}
)
test ! -e "$HOME/.cache/tool""#,
            *SYSTEM_PROBE
        );
        let output = Target::local().shell(&script, &["codex", "firstmate"], 12)?;
        let report = parse_system(std::str::from_utf8(&output)?, true)?;
        let tools = report.tools.context("expected tool inventory")?;
        assert!(tools["codex"].present);
        assert_eq!(tools["codex"].version.as_deref(), Some("codex-cli 0.99.0"));
        assert!(tools["firstmate"].present);
        Ok(())
    }

    #[test]
    fn darwin_inventory_overlaps_top_and_bounds_noisy_or_stalled_tools() -> Result<()> {
        // The first version and top must meet at the FIFO. A serial runner
        // would hit the outer deadline instead of producing the holder row.
        let probe = SYSTEM_PROBE
            .replace("/usr/bin/top ", "fixture_top ")
            .replace("/usr/sbin/sysctl ", "fixture_sysctl ")
            .replace("/usr/bin/vm_stat", "true")
            .replace("/usr/bin/memory_pressure", "true");
        let script = format!(
            r#"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkfifo "$tmp/ready" "$tmp/stall"
uname() {{ echo Darwin; }}
fixture_sysctl() {{
  case "$2" in
    vm.swapusage) echo 'used = 800M free = 0M' ;;
    *) echo 4 ;;
  esac
}}
fixture_top() {{
  read -r ready < "$tmp/ready"
  printf 'PID CMPRS COMMAND\n123 500M fixture\n'
}}
tailscale() {{ echo '{{}}'; }}
git() {{
  echo ready > "$tmp/ready"
  printf '%4096s\n' x
}}
rex() {{ echo 'Error: unknown flag: --version' >&2; return 1; }}
uv() {{ echo 'partial version'; read -r blocked < "$tmp/stall"; }}
(
{probe}
test "$(wc -c < "$probe_dir/git.version")" -eq 257
)
"#
        );
        let bytes =
            Target::local().shell(&script, &["--swap-top", "--status", "git", "rex", "uv"], 5)?;
        let output = std::str::from_utf8(&bytes)?;
        assert!(
            output.contains("swap_proc_raw\t123\t500M\tfixture"),
            "{output}"
        );
        let report = parse_system(output, true)?;
        let tools = report.tools.context("missing inventory")?;
        assert!(tools["uv"].present && tools["uv"].version.is_none());
        let extra = report.extra_tools.context("missing extra tools")?;
        assert!(extra["rex"].present && extra["rex"].version.is_none());
        assert!(
            output.find("git\t") < output.find("rex\t")
                && output.find("rex\t") < output.find("uv\t")
        );
        Ok(())
    }

    #[test]
    fn worker_count_requires_a_complete_process_listing() -> Result<()> {
        for (listing, status, expected) in [
            ("1 sh\n", "0", Some(0)),
            ("1 sh\n 2 /usr/bin/codex\n3 claude\n", "0", Some(2)),
            ("", "0", None),
            ("", "1", None),
            ("1 codex\n", "1", None),
        ] {
            assert_eq!(count_workers(listing, "", status)?, expected, "{listing:?}");
        }
        Ok(())
    }

    #[test]
    fn worker_count_matches_every_harness_process_by_basename() -> Result<()> {
        for name in harnesses::process_names() {
            let listing = format!("1 {name}\n22 /usr/local/bin/{name}\n");
            assert_eq!(count_workers(&listing, "", "0")?, Some(2), "{name}");
        }
        let mixed = "1 agy\n2 antigravity\n3 kiro-cli\n4 kiro-cli-chat\n5 /usr/local/bin/agy\n\
                     6 /Applications/Agent Tools/claude\n";
        assert_eq!(count_workers(mixed, "", "0")?, Some(6));
        let others = "1 sh\n2 claude-helper\n3 omnigent\n4 my-agy\n5 /opt/codex/node\n\
                      6 keel-loop\n7 coordinator\n8 complete\n";
        assert_eq!(count_workers(others, "", "0")?, Some(0));
        Ok(())
    }

    const HELPER_ARGV: &[(&[&str], bool)] = &[
        (&["codex"], false),
        (&["codex", "app-server", "--managed-daemon"], true),
        (&["codex", "-c", "a=b", "--strict", "exec-server"], true),
        (&["codex", "--config=a", "mcp-server"], true),
        (&["codex", "--", "login"], true),
        (&["codex", "--model", "login", "exec"], false),
        (&["codex", "exec", "app-server"], false),
        (&["codex", "resume", "abc"], false),
    ];

    #[test]
    fn worker_count_excludes_harness_daemons() -> Result<()> {
        for (argv, daemon) in HELPER_ARGV {
            let count = count_workers("1 codex\n", &argv.join(" "), "0")?;
            assert_eq!(count, Some(u32::from(!daemon)), "{argv:?}");
        }
        // Rules belong to one harness, and unreadable arguments still count.
        assert_eq!(count_workers("1 agy\n", "agy login", "0")?, Some(1));
        assert_eq!(count_workers("1 codex\n", "", "0")?, Some(1));
        Ok(())
    }

    #[test]
    fn worker_count_daemon_rules_agree_with_the_worker_roster() -> Result<()> {
        let check = r#"
import ast, json, sys
wanted = {"CODEX_DAEMON_SUBCOMMANDS", "CODEX_VALUE_FLAGS", "is_codex_daemon"}
tree = ast.parse(sys.argv[1])
tree.body = [node for node in tree.body if getattr(node, "name", None) in wanted
             or isinstance(node, ast.Assign) and node.targets[0].id in wanted]
scope = {}
exec(compile(tree, "workers_probe.py", "exec"), scope)
print(json.dumps([scope["is_codex_daemon"](argv) for argv in json.loads(sys.argv[2])]))
"#;
        let argv: Vec<_> = HELPER_ARGV.iter().map(|(argv, _)| argv).collect();
        let output = Command::new("python3")
            .args(["-I", "-c", check, include_str!("workers_probe.py")])
            .arg(serde_json::to_string(&argv)?)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected: Vec<_> = HELPER_ARGV.iter().map(|(_, daemon)| *daemon).collect();
        assert_eq!(
            serde_json::from_slice::<Vec<bool>>(&output.stdout)?,
            expected
        );
        Ok(())
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn worker_count_keeps_linux_argument_boundaries() -> Result<()> {
        use std::os::unix::process::CommandExt;
        for (last, expected) in [("app-server", 0), ("login page is broken", 1)] {
            // The shell blocks on its open stdin while the probe reads /proc.
            let mut child = Command::new("sh")
                .arg0("codex")
                .args(["-c", "read -r line; :", last])
                .stdin(std::process::Stdio::piped())
                .spawn()?;
            let count = count_workers(&format!("{} codex\n", child.id()), "", "0");
            drop(child.stdin.take());
            child.wait()?;
            assert_eq!(count?, Some(expected), "{last}");
        }
        Ok(())
    }

    #[test]
    fn unavailable_and_zero_metrics_remain_distinct() {
        let system = parse_system(
            "os\tLinux\narch\tx86_64\nhostname\tworkstation\nram_total_bytes\t256\nram_used_bytes\t512\nswap_used_bytes\t0\n",
            true,
        ).unwrap();
        assert_eq!(system.metrics.ram_total_bytes, Some(256));
        assert_eq!(system.metrics.ram_used_bytes, None);
        assert_eq!(system.metrics.swap_used_bytes, Some(0));
        assert_eq!(system.metrics.free_disk_bytes, None);
        let measured = parse_system("os\tLinux\narch\tx86_64\nhostname\tfixture\nload_1m\t1.25\ncpu_cores\t8\nactive_workers\t2\n", false).unwrap();
        assert_eq!(measured.metrics.load_1m, Some(1.25));
        assert_eq!(measured.metrics.cpu_cores, Some(8));
        assert_eq!(measured.metrics.active_workers, Some(2));
        assert_eq!(measured.metrics.active_worktrees, None);
        assert_eq!(measured.metrics.swap_attribution, None);
        assert!(!system.tools.unwrap()["git"].present);
    }

    #[test]
    fn process_sampler_denies_totals_for_truncated_unreadable_and_capped_inputs() -> Result<()> {
        let root = std::env::temp_dir().join(format!("keel-swap-sample-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        let write = |pid| -> Result<()> {
            let dir = root.join(format!("{pid}"));
            std::fs::create_dir_all(&dir)?;
            std::fs::write(
                dir.join("status"),
                format!("Name:\tfixture\nPid:\t{pid}\nVmSwap:\t1024 kB\n"),
            )?;
            Ok(())
        };
        let sample = || sample_swap(&root, Instant::now() + Duration::from_secs(5));
        write(1)?;
        assert_eq!(sample().total, Some(crate::schema::MIB));
        let path = root.join("1/status");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_len(STATUS_BYTES as u64 + 1)?;
        assert_eq!(sample().total, None);
        std::fs::remove_file(&path)?;
        assert_eq!(sample().total, None);
        std::fs::write(&path, "Name:\tfixture-without-swap\nPid:\t1\n")?;
        assert_eq!(sample().total, None);
        for pid in 2..=PROCESS_SAMPLE_LIMIT + 1 {
            write(pid)?;
        }
        let capped = sample();
        std::fs::remove_dir_all(root)?;
        assert_eq!(capped.total, None);
        assert_eq!(capped.top.len(), 5);

        let system = parse_system_with_sample(
            "os\tLinux\narch\tx86_64\nhostname\tfixture\nswap_used_bytes\t8589934592\ntmpfs_tmp_bytes\t12884901888\npsi_some_avg10\t0\n",
            false,
            Some(capped),
        )?;
        let metrics = &system.metrics;
        assert_eq!(metrics.process_sample_status, Some("partial"));
        let attribution = metrics
            .swap_attribution
            .as_ref()
            .context("swap attribution")?;
        assert_eq!(attribution.tmpfs_tmp_bytes, Some(12 * crate::schema::GIB));
        assert_eq!(attribution.cause, "cold_process_swap");
        assert_eq!(attribution.process_swap_bytes, None);
        assert!(
            serde_json::to_value(attribution)?
                .get("process_swap_bytes")
                .is_none()
        );

        let resources = crate::schema::Resources::default();
        assert!(
            crate::decisions::host_pressure_items(&[("fixture", metrics, &resources)], None)
                .is_empty()
        );
        let capped_resources = crate::schema::Resources {
            cold_swap_ceiling_mb: Some(4096),
            ..resources
        };
        let items =
            crate::decisions::host_pressure_items(&[("fixture", metrics, &capped_resources)], None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].pressure_cause, Some("cold_process_swap"));
        assert_eq!(
            items[0].title,
            "Host fixture: 8.00 GiB swap (sampled holder: fixture)"
        );
        assert!(items[0].why.contains("sampled holders: fixture"));
        Ok(())
    }

    #[test]
    fn pressure_survives_unknown_low_and_tmpfs_swap() {
        for sample in [
            "",
            "swap_used_bytes\t0\n",
            "swap_used_bytes\t8589934592\ntmpfs_tmp_bytes\t4294967296\nprocess_swap_bytes\t0\n",
        ] {
            let system = parse_system(
                &format!(
                    "os\tLinux\narch\tx86_64\nhostname\tfixture\npsi_some_avg10\t24\n{sample}"
                ),
                false,
            )
            .unwrap();
            assert_eq!(
                system.metrics.swap_attribution.unwrap().cause,
                "active_pressure"
            );
        }
        let system = parse_system(
            "os\tLinux\narch\tx86_64\nhostname\tfixture\npsi_some_avg10\t0\n",
            false,
        )
        .unwrap();
        assert_eq!(system.metrics.swap_used_bytes, None);
        assert_eq!(system.metrics.swap_attribution.unwrap().cause, "unknown");
        let system = parse_system(
            "os\tLinux\narch\tx86_64\nhostname\tfixture\nswap_used_bytes\t0\nshmem_bytes\t2\n",
            false,
        )
        .unwrap();
        assert_eq!(system.metrics.swap_attribution.unwrap().cause, "unknown");
    }

    #[test]
    fn swap_attribution_distinguishes_tmpfs_bloat_active_pressure_and_cold_process_swap() {
        let gib = crate::schema::GIB;
        let mib = crate::schema::MIB;
        let linux_tmpfs = parse_system(
            &format!(
                "os\tLinux\narch\tx86_64\nhostname\tworker\nswap_used_bytes\t{}\nshmem_bytes\t{}\ntmpfs_tmp_bytes\t{}\nprocess_swap_bytes\t{}\npsi_some_avg10\t0.00\nswap_proc\t1935\t{}\tsystemd-journal\n",
                8 * gib,
                3 * gib,
                12 * gib,
                2 * mib,
                2 * mib,
            ),
            false,
        )
        .unwrap();
        let attr = linux_tmpfs.metrics.swap_attribution.unwrap();
        assert_eq!(attr.cause, "tmpfs_bloat");
        assert!(attr.summary.contains("/tmp tmpfs holds 12.00 GiB"));
        assert!(attr.summary.contains("VmSwap is 2 MiB"));
        assert!(attr.summary.contains("PSI avg10 0.00%"));
        assert_eq!(attr.top_processes.len(), 1);

        let linux_active = parse_system(
            &format!(
                "os\tLinux\narch\tx86_64\nhostname\tworker\nswap_used_bytes\t{}\nprocess_swap_bytes\t{}\npsi_some_avg10\t24.50\nswap_proc\t412\t{}\trustc\n",
                4 * gib,
                4 * gib,
                3 * gib,
            ),
            false,
        )
        .unwrap();
        let active_attr = linux_active.metrics.swap_attribution.unwrap();
        assert_eq!(active_attr.cause, "active_pressure");
        assert!(active_attr.summary.contains("PSI avg10 24.50%"));
        assert!(active_attr.summary.contains("rustc (PID 412, 3.00 GiB)"));

        let darwin_cold = parse_system(
            &format!(
                "os\tDarwin\narch\tarm64\nhostname\tlaptop\nswap_used_bytes\t{}\nmemory_free_percent\t38\ncompressor_stored_bytes\t{}\nswap_proc_raw\t83655\t4616M+\tCodex Computer Use\nswap_proc_raw\t47925\t1020M\tdartaotruntime\nswap_proc_raw\t99\t12M\tsmallproc\n",
                9 * gib,
                10 * gib,
            ),
            false,
        )
        .unwrap();
        let cold_attr = darwin_cold.metrics.swap_attribution.unwrap();
        assert_eq!(cold_attr.cause, "cold_process_swap");
        assert_eq!(cold_attr.memory_free_percent, Some(38));
        assert_eq!(cold_attr.top_processes.len(), 2);
        assert_eq!(cold_attr.top_processes[0].pid, 83655);
        assert_eq!(cold_attr.top_processes[0].command, "Codex Computer Use");
        assert!(cold_attr.summary.contains("38% free"));
        assert!(cold_attr.summary.contains("Codex Computer Use (PID 83655"));

        let normal = parse_system(
            &format!(
                "os\tDarwin\narch\tarm64\nhostname\tlaptop\nswap_used_bytes\t{}\nmemory_free_percent\t72\n",
                64 * mib,
            ),
            false,
        )
        .unwrap();
        assert_eq!(normal.metrics.swap_attribution.unwrap().cause, "normal");
        assert_eq!(normal.metrics.active_memory_pressure, Some(false));
        assert_eq!(normal.metrics.swap_total_bytes, None);

        let linux_partition = parse_system(
            &format!(
                "os\tLinux\narch\tx86_64\nhostname\tworker\nswap_used_bytes\t{}\nswap_total_bytes\t{}\npsi_some_avg10\t0.25\n",
                2 * gib,
                8 * gib,
            ),
            false,
        )
        .unwrap();
        assert_eq!(linux_partition.metrics.swap_used_bytes, Some(2 * gib));
        assert_eq!(linux_partition.metrics.swap_total_bytes, Some(8 * gib));
        assert_eq!(linux_partition.metrics.active_memory_pressure, Some(false));
    }
    #[test]
    fn swap_io_window_runs_only_for_detailed_inventory() -> Result<()> {
        let detailed = &["--memory", "--status", "git"][..];
        for (args, after, expected) in [
            (&[][..], "7 9", None),
            (&["--memory"][..], "7 9", None),
            (detailed, "7 9", Some(true)),
            (detailed, "7 10", Some(false)),
            (detailed, "0 0", None),
            (detailed, "", None),
        ] {
            // Replace the one-second window with the counters seen at its end.
            let probe = SYSTEM_PROBE
                .replace("/proc/meminfo", "\"$tmp/meminfo\"")
                .replace("/proc/pressure/memory", "\"$tmp/psi\"")
                .replace("/proc/vmstat", "\"$tmp/vmstat\"")
                .replace("sleep 1 >/dev/null 2>&1 &", "counters $after &");
            let script = format!(
                r#"
after=$1; shift
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
uname() {{ echo Linux; }}
git() {{ echo 'git version 1'; }}
counters() {{
  : > "$tmp/window"
  printf 'pswpin %s\npswpout %s\n' "${{1:-}}" "${{2:-}}" > "$tmp/vmstat"
}}
counters 7 9
rm "$tmp/window"
printf 'SwapTotal: 100 kB\nSwapFree: 2 kB\n' > "$tmp/meminfo"
printf 'some avg10=0.00 avg60=0.00\n' > "$tmp/psi"
(
{probe}
)
[ ! -e "$tmp/window" ] || printf 'window\t1\n'
"#
            );
            let mut argv = vec![after];
            argv.extend(args);
            let bytes = Target::local().shell(&script, &argv, 12)?;
            let output = std::str::from_utf8(&bytes)?;
            assert_eq!(output.contains("window\t1"), args == detailed, "{output}");
            let system = parse_system(output, false)?;
            assert_eq!(system.metrics.swap_io_quiet, expected, "{output}");
        }
        Ok(())
    }

    #[test]
    fn swap_io_observation_accepts_measured_values_only() {
        let header = "os\tLinux\narch\tx86_64\nhostname\tfixture\n";
        for (suffix, expected) in [
            ("", None),
            ("swap_io_quiet\t1\n", Some(true)),
            ("swap_io_quiet\t0\n", Some(false)),
            ("swap_io_quiet\tunknown\n", None),
        ] {
            let system = parse_system(&format!("{header}{suffix}"), false).unwrap();
            assert_eq!(system.metrics.swap_io_quiet, expected);
        }
    }
}
