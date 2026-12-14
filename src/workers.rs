//! Bounded worker probes and their shared CLI and API report.

use std::collections::BTreeSet;
use std::thread;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::schema::{Connection, Fleet};

const MAX_WORKERS: usize = 32;
const MAX_REPORT_BYTES: usize = 32 * 1024;
const MAX_LABEL_BYTES: usize = 96;
const ACTIVE_CPU_PERCENT: f64 = 0.5;
const SECRET_MARKERS: &str = concat!(
    "api-key bearer sk- gh",
    "p_ gho_ ghu_ ghs_ ghr_ github_pat_ eyj tskey- xoxb- akia aiza"
);

/// Bound the SSH connection and the command together.
pub const PROBE_SECONDS: u64 = 4;
pub const PROBE_SHELL: &str = "exec python3 -IBS -c \"$1\" \"$2\"";
const PROBE_SCRIPT: &str = concat!(
    include_str!("worker_activity_probe.py"),
    "\n",
    include_str!("workers_probe.py")
);
pub const PROBE_ARGS: &[&str] = &[PROBE_SCRIPT, SECRET_MARKERS];
const MAX_ACTIVITY_BYTES: usize = 48 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    Codex,
    Claude,
    Antigravity,
    Kiro,
    KeelLoop,
    Other,
}

impl Harness {
    fn summary(&self) -> &'static str {
        match self {
            Self::Codex => "Codex worker",
            Self::Claude => "Claude worker",
            Self::Antigravity => "Antigravity worker",
            Self::Kiro => "Kiro worker",
            Self::KeelLoop => "Keel loop",
            Self::Other => "Firstmate worker",
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Working,
    Idle,
}

impl State {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Idle => "idle",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LiveWorker {
    pub host: String,
    pub pid: u32,
    pub harness: Harness,
    pub state: State,
    pub elapsed: String,
    pub cpu_percent: f64,
    pub rss_mb: u64,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub summary: &'static str,
    pub current_action: Option<String>,
    pub last_tool: Option<String>,
}

#[derive(Deserialize)]
struct Sample {
    pid: u32,
    harness: Harness,
    elapsed: String,
    cpu_percent: f64,
    rss_mb: u64,
    worktree: Option<String>,
    branch: Option<String>,
    #[serde(default)]
    recently_active: bool,
    current_action: Option<String>,
    last_tool: Option<String>,
}

fn label(value: &str, allow_slash: bool) -> bool {
    !value.is_empty()
        && value.len() <= MAX_LABEL_BYTES
        && value
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('-') && part != "." && part != "..")
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'-')
                || (allow_slash && byte == b'/')
        })
        && {
            let folded = value.to_ascii_lowercase();
            !SECRET_MARKERS.split_ascii_whitespace().any(|marker| {
                folded.match_indices(marker).any(|(index, _)| {
                    index == 0 || !folded.as_bytes()[index - 1].is_ascii_alphanumeric()
                })
            })
        }
}

fn elapsed_valid(value: &str) -> bool {
    if value.len() > 20 {
        return false;
    }
    let clock = if let Some((days, clock)) = value.split_once('-') {
        if days.is_empty() || !days.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        clock
    } else {
        value
    };
    matches!(clock.len(), 5 | 8)
        && clock
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn decode(host_id: &str, raw_json: &[u8]) -> Result<Vec<LiveWorker>> {
    ensure!(
        raw_json.len() <= MAX_REPORT_BYTES,
        "worker probe output is oversized"
    );
    let samples: Vec<Sample> = serde_json::from_slice(raw_json)?;
    let mut seen = BTreeSet::new();
    Ok(samples
        .into_iter()
        .filter(|sample| {
            sample.pid != 0
                && elapsed_valid(&sample.elapsed)
                && sample.cpu_percent.is_finite()
                && sample.cpu_percent >= 0.0
                && seen.insert(sample.pid)
        })
        .take(MAX_WORKERS)
        .map(|sample| LiveWorker {
            host: host_id.to_owned(),
            pid: sample.pid,
            summary: sample.harness.summary(),
            harness: sample.harness,
            state: if sample.cpu_percent > ACTIVE_CPU_PERCENT || sample.recently_active {
                State::Working
            } else {
                State::Idle
            },
            elapsed: sample.elapsed,
            cpu_percent: sample.cpu_percent,
            rss_mb: sample.rss_mb,
            worktree: sample.worktree.filter(|value| label(value, false)),
            branch: sample.branch.filter(|value| label(value, true)),
            current_action: clean_optional(sample.current_action, 120),
            last_tool: clean_optional(sample.last_tool, 48),
        })
        .collect())
}

/// Decode a single host's sample without access to the host or the filesystem.
pub fn parse_host_workers(host_id: &str, raw_json: &str) -> Vec<LiveWorker> {
    decode(host_id, raw_json.as_bytes()).unwrap_or_default()
}

#[derive(Default, Serialize)]
pub struct Roster {
    pub total_workers: usize,
    pub working: usize,
    pub idle: usize,
    pub hosts_probed: usize,
    pub hosts_unavailable: Vec<String>,
    pub workers: Vec<LiveWorker>,
}

pub fn collect(
    fleet: Option<&Fleet>,
    host_filter: Option<&str>,
    probe: impl Fn(&Connection) -> Result<Vec<u8>> + Sync,
) -> Result<Roster> {
    let matches_host = |id| host_filter.is_none_or(|filter| filter == id);
    let local = Connection::Local {};
    let hosts: Vec<_> = match fleet {
        None => [("local", &local)]
            .into_iter()
            .filter(|(id, _)| matches_host(*id))
            .collect(),
        Some(fleet) => fleet
            .hosts
            .iter()
            .filter(|(id, _)| matches_host(id.as_str()))
            .map(|(id, host)| (id.as_str(), &host.connection))
            .collect(),
    };
    ensure!(!hosts.is_empty(), "unknown worker host");

    let mut roster = thread::scope(|scope| {
        let probe = &probe;
        let tasks: Vec<_> = hosts
            .into_iter()
            .map(|(id, connection)| {
                let task = thread::Builder::new().spawn_scoped(scope, move || {
                    let output = probe(connection)?;
                    decode(id, &output)
                });
                (id, task)
            })
            .collect();
        let mut roster = Roster {
            hosts_probed: tasks.len(),
            ..Roster::default()
        };
        for (id, task) in tasks {
            match task.ok().and_then(|task| task.join().ok()) {
                Some(Ok(workers)) => roster.workers.extend(workers),
                _ => roster.hosts_unavailable.push(id.to_owned()),
            }
        }
        roster
    });
    roster.total_workers = roster.workers.len();
    roster.working = roster
        .workers
        .iter()
        .filter(|worker| worker.state == State::Working)
        .count();
    roster.idle = roster.total_workers - roster.working;
    Ok(roster)
}

// The sessions redactor belongs to the binary, while workers is a library module.
// Keep this boundary sanitizer here until a shared library redactor is available.
fn clean_text(value: &str, limit: usize) -> String {
    let value: String = value
        .chars()
        .filter(|c| !matches!(*c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
        .filter(|c| !c.is_control() || c.is_whitespace())
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let mut words = Vec::new();
    let mut hide_next = false;
    for word in value.split_whitespace() {
        let folded = word.to_ascii_lowercase();
        if folded.contains("-----begin") {
            words.push("[REDACTED]");
            break;
        }
        if hide_next {
            hide_next = false;
            continue;
        }
        if SECRET_MARKERS
            .split_ascii_whitespace()
            .chain(["password=", "token="])
            .any(|marker| folded.contains(marker))
        {
            words.push("[REDACTED]");
            let tail = folded.trim_end_matches(['\'', '"', ':', '=']);
            hide_next = ["bearer", "api-key", "password", "token"]
                .iter()
                .any(|marker| tail.ends_with(marker));
        } else {
            words.push(word);
        }
    }
    words.join(" ").chars().take(limit).collect()
}

fn clean_optional(value: Option<String>, limit: usize) -> Option<String> {
    value
        .map(|text| clean_text(&text, limit))
        .filter(|text| !text.is_empty())
}

#[derive(Debug, Serialize)]
pub struct WorkerActivityEvent {
    pub timestamp: Option<String>,
    pub kind: &'static str,
    pub label: String,
    pub preview: String,
}

#[derive(Debug, Serialize)]
pub struct WorkerActivity {
    pub host: String,
    pub pid: u32,
    pub harness: String,
    pub state: String,
    pub current_action: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub events: Vec<WorkerActivityEvent>,
    pub source: &'static str,
}

#[derive(Deserialize)]
struct ActivitySample {
    pid: u32,
    harness: Harness,
    state: String,
    current_action: Option<String>,
    worktree: Option<String>,
    branch: Option<String>,
    events: Vec<EventSample>,
    source: String,
}

#[derive(Deserialize)]
struct EventSample {
    timestamp: Option<String>,
    kind: String,
    label: String,
    preview: String,
}

/// Decode untrusted probe output without filesystem or network access.
pub fn parse_worker_activity(host_id: &str, pid: u32, raw_json: &str) -> Result<WorkerActivity> {
    ensure!(
        raw_json.len() <= MAX_ACTIVITY_BYTES,
        "activity probe output is oversized"
    );
    let sample: ActivitySample = serde_json::from_str(raw_json)?;
    ensure!(pid > 0 && sample.pid == pid, "activity PID mismatch");
    ensure!(
        matches!(sample.state.as_str(), "working" | "idle"),
        "invalid activity state"
    );
    let source = match sample.source.as_str() {
        "transcript" => "transcript",
        "process" => "process",
        _ => anyhow::bail!("invalid activity source"),
    };
    let skip = sample.events.len().saturating_sub(16);
    let mut events = Vec::new();
    for event in sample.events.into_iter().skip(skip) {
        let kind = match event.kind.as_str() {
            "tool" => "tool",
            "thought" => "thought",
            "output" => "output",
            "error" => "error",
            "status" => "status",
            _ => anyhow::bail!("invalid activity event kind"),
        };
        events.push(WorkerActivityEvent {
            timestamp: clean_optional(event.timestamp, 48),
            kind,
            label: clean_text(&event.label, 48),
            preview: clean_text(&event.preview, 220),
        });
    }
    let harness = match sample.harness {
        Harness::Codex => "codex",
        Harness::Claude => "claude",
        Harness::Antigravity => "antigravity",
        Harness::Kiro => "kiro",
        Harness::KeelLoop => "keel-loop",
        Harness::Other => "other",
    };
    Ok(WorkerActivity {
        host: host_id.to_owned(),
        pid,
        harness: harness.to_owned(),
        state: sample.state,
        current_action: clean_optional(sample.current_action, 120),
        worktree: sample.worktree.filter(|value| label(value, false)),
        branch: sample.branch.filter(|value| label(value, true)),
        events,
        source,
    })
}

/// A read-only, uncached four-second probe; request threads do not hold UI locks.
pub fn activity(fleet: Option<&Fleet>, host_id: &str, pid: u32) -> Result<WorkerActivity> {
    ensure!(pid > 0, "invalid worker PID");
    let local = Connection::Local {};
    let connection = match fleet {
        Some(fleet) => {
            &fleet
                .hosts
                .get(host_id)
                .ok_or_else(|| anyhow::anyhow!("unknown worker host"))?
                .connection
        }
        None => {
            ensure!(host_id == "local", "unknown worker host");
            &local
        }
    };
    let output = probe_activity(connection, pid)?;
    parse_worker_activity(host_id, pid, std::str::from_utf8(&output)?)
}

// process::Target is binary-private and has a fixed 4 MiB cap. This library
// boundary needs a 48 KiB cap. Consolidate with Target when its configurable
// runner moves into the library; process.rs is outside this change's ownership.
fn probe_activity(connection: &Connection, pid: u32) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let pid_arg = pid.to_string();
    let argv = [
        "python3",
        "-IBS",
        "-c",
        PROBE_SCRIPT,
        SECRET_MARKERS,
        &pid_arg,
    ];
    let mut command = match connection {
        Connection::Local {} => {
            let mut command = Command::new(argv[0]);
            command.args(&argv[1..]);
            command
        }
        Connection::Ssh { identity } => {
            ensure!(
                crate::schema::valid_ssh(identity),
                "invalid SSH destination"
            );
            let mut command = Command::new("ssh");
            command.args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=3",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "UpdateHostKeys=no",
                "-o",
                "ControlPath=none",
                "-o",
                "PermitLocalCommand=no",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ProxyCommand=none",
                "-o",
                "ProxyJump=none",
                "-o",
                "RemoteCommand=none",
                "-T",
                "--",
                identity,
            ]);
            let remote = argv
                .iter()
                .map(|arg| format!("'{}'", arg.replace('\'', "'\"'\"'")))
                .collect::<Vec<_>>()
                .join(" ");
            command.arg(format!("LC_ALL=C {remote}"));
            command
        }
    };
    let deadline = Instant::now() + Duration::from_secs(PROBE_SECONDS);
    let mut child = command
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let pgid = child.id();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing probe stdout"))?;
    let (output_tx, output_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(MAX_ACTIVITY_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = output_tx.send(result);
    });
    let (exit_tx, exit_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = exit_tx.send(child.wait());
    });
    let result = (|| -> Result<Vec<u8>> {
        let output =
            output_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        ensure!(
            output.len() <= MAX_ACTIVITY_BYTES,
            "activity probe output is oversized"
        );
        let status = exit_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        ensure!(status.success(), "activity probe failed");
        Ok(output)
    })();
    if result.is_err() {
        let _ = crate::job_wait::signal_group(pgid, "-KILL");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_probe_uses_bounded_correlated_files() -> Result<()> {
        let fixture = r#"
import tempfile
with tempfile.TemporaryDirectory() as directory:
    home = Path(directory).resolve()
    os.environ['HOME'] = str(home)
    cwd = home / 'project'
    cwd.mkdir()
    DEADLINE = time.monotonic() + 30
    codex = home / '.codex/sessions/2026/01/01'
    codex.mkdir(parents=True)
    def write_session(path, project, name):
        rows = [dict(type='turn_context', payload=dict(cwd=str(project)))]
        rows.extend(dict(type='response_item', timestamp=str(i), payload=dict(type='function_call', name=name,
                    arguments=json.dumps(dict(command='cargo check sk-fixture')))) for i in range(20))
        path.write_text('\n'.join(json.dumps(row) for row in rows))
    write_session(codex / 'match.jsonl', cwd, 'shell_command')
    write_session(codex / 'wrong.jsonl', home / 'other', 'wrong_tool')
    budget = [8]
    events = find_activity('codex', cwd, 16384, budget)
    assert len(events) == 16 and events[0]['timestamp'] == '4', events
    assert all(row['label'] == 'shell_command' for row in events)
    assert all('sk-fixture' not in row['preview'] for row in events)
    assert current_activity(events)[0].startswith('Running cargo check'), events
    assert not find_activity('codex', home / 'missing', 16384, [8])
    assert not find_activity('codex', cwd, 16384, [0])
    encoded = str(cwd).replace(os.sep, '-')
    claude = home / '.claude-alternate/projects' / encoded
    claude.mkdir(parents=True)
    (claude / 'session.jsonl').write_text(json.dumps(dict(message=dict(role='assistant', content=[
        dict(type='thinking', thinking='private reasoning'),
        dict(type='tool_use', name='Edit', input=dict(file_path='src/module.rs')),
        dict(type='text', text='Bearer fixture')]))))
    events = find_activity('claude', cwd, 16384, [8])
    assert [e['kind'] for e in events] == ['thought', 'tool', 'output'], events
    assert events[0]['preview'] == 'Thinking' and events[-1]['preview'] == '[REDACTED]', events
    agy = home / '.gemini/antigravity-cli/brain/session/.system_generated/logs'
    agy.mkdir(parents=True)
    write_session(agy / 'transcript.jsonl', cwd, 'run_command')
    assert find_activity('antigravity', cwd, 16384, [8])[-1]['label'] == 'run_command'
    jobs = cwd / '.keel/jobs'
    jobs.mkdir(parents=True)
    (jobs / 'job.log').write_text('building\n-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----\ndone\n')
    events = find_activity('keel-loop', cwd, 16384, [8])
    assert 'secret' not in json.dumps(events) and events[-1]['preview'] == 'done', events
    (jobs / 'link.log').symlink_to(jobs / 'job.log')
    assert all(p.name != 'link.log' for p in transcript_candidates('keel-loop', cwd))
    big = jobs / 'big.log'
    big.write_text('x' * 70000 + '\nlast line\n')
    assert transcript_tail(big, 16384) == 'last line\n'
    for i in range(12):
        write_session(codex / (str(i) + '.jsonl'), cwd, 'Bash')
    assert len(transcript_candidates('codex', cwd)) == 8
    pat_token = 'ghp' + '_fixture'
    for secret in ['sk-fixture', pat_token, 'Bearer fixture', 'tskey-fixture', 'token=fixture', 'sk\u200b-fixture']:
        assert 'fixture' not in scrub(secret, 220), secret
    assert len(scrub('a' * 500, 220)) == 220
    assert event_rows(json.dumps(dict(role='assistant', content='Completed work')))[0]['preview'] == 'Completed work'
    assert event_rows(json.dumps(dict(speaker='assistant', message='Completed work')))[0]['preview'] == 'Completed work'
    assert event_rows('{broken\n' + json.dumps(dict(type='error', text='failed')))[0]['kind'] == 'error'
"#;
        let output = std::process::Command::new("python3")
            .args(["-IBS", "-c", "import sys; scope = {'__name__': 'fixture'}; exec(sys.argv[2], scope); exec(sys.argv[3], scope)", SECRET_MARKERS, PROBE_SCRIPT, fixture])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[test]
    fn activity_limits_and_unknown_hosts_fail_closed() -> Result<()> {
        let events: Vec<_> = (0..20).map(|i| serde_json::json!({"kind":"output", "timestamp":i.to_string(), "label":"Output", "preview":"x".repeat(500)})).collect();
        let mut raw = serde_json::json!({"pid":1,"harness":"codex","state":"idle","source":"process","events":events});
        let parsed = parse_worker_activity("local", 1, &raw.to_string())?;
        assert_eq!(parsed.events.len(), 16);
        assert_eq!(parsed.events[0].timestamp.as_deref(), Some("4"));
        assert!(parsed.events.iter().all(|event| event.preview.len() == 220));
        raw["events"][19]["kind"] = serde_json::json!("unknown");
        assert!(parse_worker_activity("local", 1, &raw.to_string()).is_err());
        assert!(parse_worker_activity("local", 1, &"x".repeat(MAX_ACTIVITY_BYTES + 1)).is_err());
        assert!(activity(None, "unknown", 1).is_err());
        assert!(activity(None, "local", 0).is_err());
        assert_eq!(clean_text("sk\u{200b}-fixture", 120), "[REDACTED]");
        assert_eq!(clean_text("'Bearer fixture'", 120), "[REDACTED]");
        assert_eq!(clean_text("sk-\0fixture", 120), "[REDACTED]");
        Ok(())
    }

    #[test]
    fn current_activity_is_bounded_and_redacted() {
        let raw = serde_json::json!([{"pid":42,"harness":"codex","elapsed":"00:02",
            "cpu_percent":1,"rss_mb":10,"current_action":format!("Running sk-secret\n{}", "x".repeat(200)),
            "last_tool":format!("Bash{}", "x".repeat(70))}]);
        let workers = parse_host_workers("local", &raw.to_string());
        assert_eq!(workers.len(), 1);
        let action = workers[0].current_action.as_deref().unwrap_or_default();
        assert!(action.contains("[REDACTED]"));
        assert!(!action.contains("sk-secret"));
        assert!(!action.contains('\n'));
        assert_eq!(action.chars().count(), 120);
        assert_eq!(
            workers[0]
                .last_tool
                .as_deref()
                .unwrap_or_default()
                .chars()
                .count(),
            48
        );
    }

    #[test]
    fn activity_decodes_only_supported_events_and_scrubs_all_text() -> Result<()> {
        let raw = serde_json::json!({"pid":42,"harness":"claude","state":"working",
        "current_action":"Bearer secret", "worktree":"project", "branch":"main", "source":"transcript",
        "events":[
            {"kind":"tool","label":"Bash","preview":"sk-secret"},
            {"kind":"thought","label":"Thinking","preview": concat!("ghp", "_secret")},
            {"kind":"output","label":"Output","preview":"Bearer secret"},
            {"kind":"error","label":"Error","preview":"tskey-secret"},
            {"kind":"status","label":"Status","preview":"-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----"}
        ]});
        let activity = parse_worker_activity("local", 42, &raw.to_string())?;
        assert_eq!(activity.events.len(), 5);
        for event in activity.events {
            assert_eq!(event.preview, "[REDACTED]");
        }
        assert!(parse_worker_activity("local", 43, &raw.to_string()).is_err());
        Ok(())
    }
}
