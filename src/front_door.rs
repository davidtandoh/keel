//! Aggregate, read-only relay health on the configured control-plane host.
//!
//! Liveness comes from evidence the relay publishes, never from a process-name
//! guess. The relay writes `status.json` (`{"pid": N}`) in its state directory,
//! or serves a loopback health endpoint. Three variables override the defaults:
//! `KEEL_FRONT_DOOR_STATE_DIR`, `KEEL_FRONT_DOOR_STATUS_FILE` and
//! `KEEL_FRONT_DOOR_HEALTH_URL`. Paths resolve on the control-plane host.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::{process::Target, schema};

// `component.rs` and `adapters.rs` match this relay executable name.
pub const LEGACY_PROGRAM: &str = "external-relay";
const PROBE_SECONDS: u64 = 4;
const PROBE: &str = r#"
import datetime, http.client, itertools, json, os, pathlib, re, sqlite3, stat, subprocess, sys, time, urllib.parse, urllib.request
home = pathlib.Path(os.environ.get('KEEL_TEST_HOME') or os.environ['HOME'])
def safe(path):
    for part in (path, *path.parents):
        if part.is_symlink(): raise ValueError('refusing symlink')
def resolve(text):
    path = home / text[2:] if text.startswith('~/') else pathlib.Path(text)
    if not path.is_absolute() or '..' in path.parts: raise ValueError('path must be absolute or start with ~/')
    safe(path)
    return path
root = resolve(sys.argv[1] or '~/.local/state/external-relay')
status_file = resolve(sys.argv[2]) if sys.argv[2] else root / 'status.json'
safe(status_file)
def pid_live(path):
    # The relay started before it wrote the file. A later start time means the
    # PID now belongs to another process.
    try:
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid(): return False
        with path.open('rb') as handle: pid = json.loads(handle.read(4096)).get('pid')
        if type(pid) is not int or pid <= 1: return False
        row = subprocess.run(['ps','-o','stat=,etime=','-p',str(pid)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=1, env={**os.environ,'LC_ALL':'C'}).stdout.decode('ascii','replace').split()
        match = re.fullmatch(r'(?:(?:(\d+)-)?(\d+):)?(\d+):(\d+)', row[1]) if len(row) == 2 else None
        if match is None or row[0].startswith(('Z','X')): return False
        days, hours, minutes, seconds = (int(part or 0) for part in match.groups())
        started = time.time() - (days * 86400 + hours * 3600 + minutes * 60 + seconds)
        return started <= info.st_mtime + 2
    except (OSError, ValueError, AttributeError, subprocess.TimeoutExpired): return False
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args): return None
def health_live(url):
    parts = urllib.parse.urlsplit(url)
    if parts.scheme != 'http' or parts.hostname not in ('127.0.0.1','::1','localhost') or parts.username: raise ValueError('health URL must be loopback HTTP')
    try:
        with urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect).open(url, timeout=1) as reply: return reply.status == 200
    except (OSError, ValueError, http.client.HTTPException): return False
live = health_live(sys.argv[3]) if sys.argv[3] else pid_live(status_file)
counts = {'pending':0,'delivered':0,'failed':0}; last = None; db_found = False
if root.is_dir():
    for path in sorted(itertools.islice(root.iterdir(), 64)):
        safe(path)
        if path.suffix not in ('.db','.sqlite','.sqlite3') or not path.is_file(): continue
        db_found = True
        stamp = datetime.datetime.fromtimestamp(path.stat().st_mtime, datetime.timezone.utc).isoformat().replace('+00:00','Z')
        db_last = None
        uri = path.as_uri() + '?mode=ro&immutable=1'
        con = sqlite3.connect(uri, uri=True, timeout=0.2)
        try:
            tables = {row[0] for row in con.execute("SELECT name FROM sqlite_master WHERE type='table' AND name IN ('outbox','events')")}
            if 'events' in tables:
                columns = {row[1] for row in con.execute('PRAGMA table_info(events)')}
                if {'packet','attempts'} <= columns:
                    pending, failed, delivered = con.execute('SELECT SUM(CASE WHEN packet IS NOT NULL AND attempts=0 THEN 1 ELSE 0 END), SUM(CASE WHEN packet IS NOT NULL AND attempts>0 THEN 1 ELSE 0 END), SUM(CASE WHEN packet IS NULL THEN 1 ELSE 0 END) FROM events').fetchone()
                    counts['pending'] += pending or 0
                    counts['failed'] += failed or 0
                    counts['delivered'] += delivered or 0
            elif 'outbox' in tables:
                columns = {row[1] for row in con.execute('PRAGMA table_info(outbox)')}
                if 'status' not in columns: continue
                for status, count in con.execute("SELECT status, COUNT(*) FROM outbox WHERE status IN ('pending','delivered','failed') GROUP BY status"):
                    counts[status] += count
                time_col = next((name for name in ('updated_at','updated_utc','created_at','created_utc') if name in columns), None)
                if time_col:
                    value = con.execute('SELECT MAX(' + time_col + ') FROM outbox').fetchone()[0]
                    if value is not None:
                        db_last = str(value)[:64]
        finally: con.close()
        value = db_last or stamp
        last = max(last, value) if last else value
print(json.dumps({'relay_process_live':live,'outbox_present':db_found,'outbox':counts,'last_activity_utc':last},sort_keys=True))
"#;

#[derive(Args)]
pub struct Options {
    #[arg(long)]
    pub config: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum Command {
    Status(Options),
}

impl Command {
    pub fn json_requested(&self) -> bool {
        match self {
            Self::Status(o) => o.json,
        }
    }
    pub fn run(self, out: &mut impl Write) -> Result<ExitCode> {
        match self {
            Self::Status(options) => {
                let fleet = schema::load(&options.config)?;
                let value = status(Some(&fleet));
                if options.json {
                    crate::json(out, &value)?;
                } else {
                    writeln!(out, "{}", serde_json::to_string_pretty(&value)?)?;
                }
                Ok(ExitCode::SUCCESS)
            }
        }
    }
}

pub fn status(fleet: Option<&schema::Fleet>) -> Value {
    let declaration = fleet.and_then(|fleet| fleet.front_door.as_ref());
    let configured = declaration.is_some();
    let enabled = declaration.is_some_and(|door| door.enabled);
    let adapter = declaration.map(|door| &door.adapter);
    let host = fleet.and_then(|fleet| {
        fleet
            .topology
            .control_plane
            .as_ref()
            .map(|plane| plane.host.as_str())
            .or_else(|| {
                fleet
                    .hosts
                    .iter()
                    .find(|(_, host)| matches!(host.connection, schema::Connection::Local {}))
                    .map(|(id, _)| id.as_str())
            })
    });
    let mut value = json!({"configured":configured,"enabled":enabled,"adapter":adapter,"host":host,
        "relay_process_live":false,"outbox_present":false,"outbox":{"pending":0,"delivered":0,"failed":0},"last_activity_utc":null});
    if !enabled {
        return value;
    }
    let Some(target_host) = fleet.and_then(|fleet| host.and_then(|id| fleet.hosts.get(id))) else {
        value["status"] = json!("unavailable");
        return value;
    };
    let target = match &target_host.connection {
        schema::Connection::Local {} => Target::local(),
        schema::Connection::Ssh { identity } => Target::ssh(identity),
    };
    let [state_dir, status_file, health_url] = [
        "KEEL_FRONT_DOOR_STATE_DIR",
        "KEEL_FRONT_DOOR_STATUS_FILE",
        "KEEL_FRONT_DOOR_HEALTH_URL",
    ]
    .map(|name| std::env::var(name).unwrap_or_default());
    match target
        .shell(
            "exec python3 -c \"$1\" \"$2\" \"$3\" \"$4\"",
            &[PROBE, &state_dir, &status_file, &health_url],
            PROBE_SECONDS,
        )
        .and_then(|bytes| Ok(serde_json::from_slice::<Value>(&bytes)?))
    {
        Ok(probe) => {
            if let Some(fields) = probe.as_object() {
                for (key, field) in fields {
                    value[key] = field.clone();
                }
            }
            value["status"] = json!("available");
        }
        Err(_) => value["status"] = json!("unavailable"),
    }
    value
}
