//! Aggregate, read-only relay health on the configured control-plane host.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::{process::Target, schema};

// Existing installations and component lockfiles can still use this binary name.
pub const LEGACY_PROGRAM: &str = "grok-bot";
const PROBE_SECONDS: u64 = 4;
const PROBE: &str = r#"
import datetime, itertools, json, os, pathlib, sqlite3, subprocess, sys
home = pathlib.Path(os.environ.get('KEEL_TEST_HOME') or os.environ['HOME'])
def safe(path):
    for part in (path, *path.parents):
        if part.is_symlink(): raise ValueError('refusing symlink')
root = home / '.local/state/external-relay'
safe(root)
if not root.exists():
    root = home / '.local/state/firstmate-grokbot-relay'
    safe(root)
live = False
try:
    proc = subprocess.Popen(['ps','-axo','pid=,comm=,args='], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    data = proc.stdout.read(65537)
    if proc.poll() is None: proc.kill()
    proc.wait(timeout=1)
    for line in data[:65536].splitlines():
        parts = line.split(maxsplit=2)
        if len(parts) < 3 or parts[0] == str(os.getpid()).encode(): continue
        comm, args = parts[1], parts[2]
        if comm.endswith(b'external-relay') or b'grokbot-relay' in comm or (b' -c ' not in args and any(token == b'relay.py' or token.endswith(b'/relay.py') for token in args.split())):
            live = True; break
except (OSError, subprocess.TimeoutExpired): pass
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
            .map(|plane| plane.omnigent_host.as_str())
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
    match target
        .shell("exec python3 -c \"$1\"", &[PROBE], PROBE_SECONDS)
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
