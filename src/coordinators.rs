//! Read-only coordinator checkout and session hygiene.
//!
//! A coordinator is any checkout named by a host's `coordinator_checkout` or, for
//! the local host, by `KEEL_COORDINATOR_CHECKOUT`. Nothing is probed otherwise.
//! An optional descriptor inside the checkout names its files. Without one, the
//! probe looks for common file names.
use std::path::{Component, Path, PathBuf};
use std::thread;

use serde::{Deserialize, Serialize};

use crate::accounts;
use crate::managed_fs;
use crate::process::Target;
use crate::schema::{Capability, Connection, Fleet, Host};
use keel::setup_hub::method_pack::{L0_BUDGET_BYTES, L0_BUDGET_LINES};

pub(crate) fn is_oversized_agents_md(reachable: bool, bytes: usize, lines: usize) -> bool {
    reachable && (bytes > L0_BUDGET_BYTES || lines > L0_BUDGET_LINES)
}

/// Local coordinator checkout for a host without `coordinator_checkout`.
pub(crate) const CHECKOUT_ENV: &str = "KEEL_COORDINATOR_CHECKOUT";

/// Optional JSON object inside a coordinator checkout. Every key is optional:
/// `accounts_dir`, `quota_floor_file` and `holds_file` are relative paths, and
/// `process_markers` lists extra words that identify its running process.
const DESCRIPTOR: &str = ".keel/coordinator.json";
const DESCRIPTOR_BYTES: usize = 64 * 1024;

const HOLDS_FILES: [&str; 6] = [
    "holds.md",
    "backlog.md",
    "data/holds.md",
    "data/backlog.md",
    "docs/backlog.md",
    "tasks/backlog.md",
];

struct Configured<'a> {
    host: String,
    role: &'static str,
    target: Target<'a>,
    checkout: String,
}

pub(crate) fn env_checkout() -> Option<String> {
    let value = std::env::var(CHECKOUT_ENV).ok()?;
    let relative = value.strip_prefix("~/").or(value.strip_prefix('/'))?;
    (value.len() <= 4096
        && !value.chars().any(char::is_control)
        && !relative.split('/').any(|part| part == ".."))
    .then_some(value)
}

/// Every host with an explicitly configured coordinator checkout.
fn checkouts<'a>(fleet: Option<&'a Fleet>, env: Option<&str>) -> Vec<Configured<'a>> {
    let mut rows: Vec<_> = fleet
        .into_iter()
        .flat_map(|fleet| &fleet.hosts)
        .filter_map(|(id, host)| {
            Some(Configured {
                host: id.clone(),
                role: role(host),
                target: match &host.connection {
                    Connection::Local {} => Target::local(),
                    Connection::Ssh { identity } => Target::ssh(identity),
                },
                checkout: host.coordinator_checkout.clone()?,
            })
        })
        .collect();
    if let Some((id, checkout)) = local_checkout(fleet, env)
        && !rows.iter().any(|row| row.host == id)
    {
        let role = fleet
            .and_then(|fleet| fleet.hosts.get(&id))
            .map_or("coordinator", role);
        rows.push(Configured {
            host: id,
            role,
            target: Target::local(),
            checkout,
        });
    }
    rows
}

fn role(host: &Host) -> &'static str {
    let has = |capability| host.capabilities.contains(&capability);
    if has(Capability::CoordinatorHelper) && !has(Capability::Coordinator) {
        "helper"
    } else {
        "coordinator"
    }
}

/// Host ID and checkout for this machine. Host configuration wins over `env`.
pub(crate) fn local_checkout(fleet: Option<&Fleet>, env: Option<&str>) -> Option<(String, String)> {
    let local = || {
        fleet
            .into_iter()
            .flat_map(|fleet| &fleet.hosts)
            .filter(|(_, host)| matches!(host.connection, Connection::Local {}))
    };
    local()
        .find_map(|(id, host)| Some((id.clone(), host.coordinator_checkout.clone()?)))
        .or_else(|| {
            let id = local().next().map_or("local", |(id, _)| id.as_str());
            Some((id.to_owned(), env?.to_owned()))
        })
}

/// The file that lists open holds: the descriptor's choice, else a common name.
pub(crate) fn holds_file(checkout: &Path) -> Option<PathBuf> {
    let descriptor = checkout.join(DESCRIPTOR);
    if managed_fs::regular_file(&descriptor).ok()?.is_some() {
        let bytes = managed_fs::read_prefix(&descriptor, DESCRIPTOR_BYTES + 1).ok()?;
        if bytes.len() > DESCRIPTOR_BYTES {
            return None;
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        if let Some(path) = value.get("holds_file") {
            let path = Path::new(path.as_str().filter(|path| !path.is_empty())?);
            return path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
                .then(|| checkout.join(path));
        }
    }
    HOLDS_FILES
        .iter()
        .map(|name| checkout.join(name))
        .find(|path| managed_fs::regular_file(path).is_ok_and(|file| file.is_some()))
}

const PROBE: &str = r#"
import heapq, itertools, json, os, pathlib, re, selectors, subprocess, sys, time
spec = json.loads(sys.argv[1]); home = pathlib.Path(os.environ.get('KEEL_TEST_HOME') or os.environ['HOME'])
raw = spec['checkout']
checkout = home / raw[2:] if raw.startswith('~/') else pathlib.Path(raw)
def directory(path): return path.is_dir() and not path.is_symlink()
def regular(path): return path.is_file() and not path.is_symlink()
def read(path, limit):
    try:
        if regular(path) and path.stat().st_size <= limit: return path.read_bytes()
    except OSError: pass
    return b''
def inside(value):
    # Descriptor paths stay in the checkout and never cross a symlink.
    if not isinstance(value, str) or not value or len(value) > 512: return None
    parts = pathlib.PurePosixPath(value).parts
    if value.startswith('/') or '..' in parts: return None
    path = checkout
    for part in parts:
        path = path / part
        if path.is_symlink(): return None
    return path
present = directory(checkout)
descriptor = {}
try:
    location = inside(spec['descriptor'])
    loaded = json.loads(read(location, 65536)) if present and location else {}
    if isinstance(loaded, dict): descriptor = loaded
except (ValueError, RecursionError): pass
agents = read(checkout / 'AGENTS.md', 131072) if present else b''
try: agents_size = (checkout / 'AGENTS.md').stat().st_size if regular(checkout / 'AGENTS.md') else 0
except OSError: agents_size = 0
account_count = 0
names = [descriptor['accounts_dir']] if 'accounts_dir' in descriptor else ['config/accounts','config/claude-accounts','accounts']
accounts = next((path for path in map(inside, names) if path and directory(path)), None)
if present and accounts:
    try: account_count = sum(1 for p in itertools.islice(accounts.iterdir(), 128) if regular(p))
    except OSError: pass
floor_files = []
if 'quota_floor_file' in descriptor: floor_files = [inside(descriptor['quota_floor_file'])]
elif present and directory(checkout / 'config'):
    try:
        with os.scandir(checkout / 'config') as entries:
            floor_files = sorted(pathlib.Path(entry.path) for entry in itertools.islice(entries, 128)
                if entry.name.endswith('.json'))[:16]
    except OSError: pass
floors = []
def scan(value, claude=False, depth=0):
    if depth > 16: return
    if isinstance(value, dict):
        claude = claude or value.get('provider') == 'claude'
        floor = value.get('floor')
        if claude and isinstance(floor, dict) and type(floor.get('min_percent')) in (int,float):
            floors.append(floor['min_percent'])
        for key, child in value.items(): scan(child, claude or key == 'claude', depth+1)
    elif isinstance(value, list):
        for child in value[:128]: scan(child, claude, depth+1)
for path in floor_files:
    try:
        if present and path: scan(json.loads(read(path, 131072)))
    except (ValueError, RecursionError): pass
markers = descriptor.get('process_markers')
markers = [word.lower() for word in markers[:16] if isinstance(word, str) and word] if isinstance(markers, list) else []
active = False; model = None; resume_id = None
try:
    process = subprocess.Popen(['ps','-axo','command='], stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL)
    sample = bytearray(); deadline = time.monotonic() + 2
    selector = selectors.DefaultSelector(); selector.register(process.stdout, selectors.EVENT_READ)
    while len(sample) <= 262144 and time.monotonic() < deadline:
        ready = selector.select(max(0, deadline-time.monotonic()))
        if not ready: break
        chunk = os.read(process.stdout.fileno(), min(8192, 262145-len(sample)))
        if not chunk: break
        sample.extend(chunk)
    selector.close()
    if process.poll() is None: process.kill()
    process.wait(timeout=1)
    for line in sample[:262144].decode('utf-8','ignore').splitlines():
        if not present or str(checkout) not in line: continue
        # The checkout path itself must not count as an agent name.
        rest = line.replace(str(checkout), '').lower()
        if not any(word in rest for word in ['claude','codex',*markers]): continue
        if 'python3 -c' in line or 'keel-probe' in line: continue
        active = True
        token = re.search(r'(?<![a-z])(opus|fable|sonnet|codex)(?![a-z])', line.lower())
        if token: model = token.group(1)
        resumed = re.search(r'--resume\s+([A-Za-z0-9-]{8,64})', line)
        if resumed: resume_id = resumed.group(1)
        break
except (OSError, subprocess.TimeoutExpired): pass
seen = 0; recent = []
# Transcript folders are named after the working directory with separators dashed.
slugs = {re.sub('[^A-Za-z0-9]', '-', str(path)) for path in (checkout, checkout.resolve())}
roots = [home / '.claude/projects']
for name in spec['claude_dirs'][:16]:
    roots.append(home / name[2:] / 'projects')
for root in roots:
    if not directory(root): continue
    stack = [root]
    while stack and seen < 4096:
        base = stack.pop()
        try:
            entries = os.scandir(base)
            with entries:
                for entry in entries:
                    seen += 1
                    if seen > 4096: break
                    path = pathlib.Path(entry.path)
                    if entry.is_dir(follow_symlinks=False):
                        if len(stack) < 128: stack.append(path)
                        continue
                    if not entry.name.endswith('.jsonl') or not entry.is_file(follow_symlinks=False): continue
                    try: stat = entry.stat(follow_symlinks=False)
                    except OSError: continue
                    if stat.st_mtime < time.time()-7*86400 or stat.st_size < 1048576: continue
                    slug = path.parent.name[:64]
                    slug = ''.join(ch for ch in slug if ch.isalnum() or ch in '-_.')
                    folder = path.parent.name
                    coordinator = any(folder == name or folder.startswith(name + '-') for name in slugs)
                    item = dict(project_slug=slug, size_bytes=stat.st_size,
                        bloat_level='red' if stat.st_size >= 2097152 else 'amber', is_coordinator=coordinator)
                    heapq.heappush(recent, (stat.st_size, str(path), item))
                    if len(recent) > 64: heapq.heappop(recent)
        except OSError: pass
    if seen > 4096: break
sessions = [row[2] for row in sorted(recent, reverse=True)[:12]]
resuming = bool(resume_id and any(row[1].endswith('/'+resume_id+'.jsonl') and row[2]['is_coordinator'] for row in recent))
print(json.dumps(dict(checkout_present=present, agents_md_bytes=agents_size,
    agents_md_lines=agents.count(b'\n') + bool(agents and not agents.endswith(b'\n')),
    active_process=active, active_model=model, resuming_bloated_session=resuming,
    bloated_sessions=sessions, floor_min_percent=min(floors) if floors else None,
    claude_accounts_count=account_count), sort_keys=True))
"#;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BloatedSession {
    pub project_slug: String,
    pub size_bytes: u64,
    pub bloat_level: String,
    pub is_coordinator: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Mate {
    pub host: String,
    pub role: String,
    pub reachable: bool,
    pub checkout_present: bool,
    pub agents_md_bytes: usize,
    pub agents_md_lines: usize,
    pub oversized_agents_md: bool,
    pub active_process: bool,
    pub active_model: Option<String>,
    pub resuming_bloated_session: bool,
    pub bloated_sessions: Vec<BloatedSession>,
    pub floor_min_percent: Option<f64>,
    pub floor_bypassed: bool,
    pub claude_accounts_count: usize,
}

#[derive(Deserialize)]
struct ProbeResult {
    checkout_present: bool,
    agents_md_bytes: usize,
    agents_md_lines: usize,
    active_process: bool,
    active_model: Option<String>,
    resuming_bloated_session: bool,
    bloated_sessions: Vec<BloatedSession>,
    floor_min_percent: Option<f64>,
    claude_accounts_count: usize,
}

#[derive(Clone, Serialize)]
pub struct Recommendation {
    pub severity: &'static str,
    pub host: String,
    pub kind: &'static str,
    pub title: &'static str,
    pub detail: String,
    pub command_hint: Option<String>,
}

#[derive(Serialize)]
pub struct Report {
    pub generated_utc: String,
    pub hosts: Vec<Mate>,
    pub recommendations: Vec<Recommendation>,
}

pub fn collect(fleet: Option<&Fleet>) -> Report {
    let account_report = accounts::collect(fleet);
    collect_with_accounts(fleet, &account_report)
}

pub(crate) fn collect_with_accounts(fleet: Option<&Fleet>, accounts: &accounts::Report) -> Report {
    let hosts = checkouts(fleet, env_checkout().as_deref());
    let claude_dirs: Vec<_> = fleet
        .into_iter()
        .flat_map(|fleet| &fleet.agent_profiles)
        .filter(|profile| profile.harness == crate::schema::AgentHarness::Claude)
        .filter_map(|profile| profile.config_dir.as_deref())
        .collect();
    let mut mates = thread::scope(|scope| {
        let claude_dirs = &claude_dirs;
        let mut handles = Vec::new();
        for row in &hosts {
            handles.push(scope.spawn(move || {
                let Configured { host, role, target, checkout } = row;
                let arg = serde_json::json!({"checkout": checkout, "claude_dirs": claude_dirs, "descriptor": DESCRIPTOR});
                let result = accounts::python(*target, PROBE, &arg.to_string())
                    .and_then(|bytes| serde_json::from_slice::<ProbeResult>(&bytes).ok());
                (host.clone(), (*role).to_string(), result)
            }));
        }
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect::<Vec<_>>()
    });
    mates.sort_by(|a, b| a.0.cmp(&b.0));
    let mut output = Vec::new();
    let mut recommendations = Vec::new();
    for (host, role, result) in mates {
        let reachable = result.is_some();
        let result = result.unwrap_or(ProbeResult {
            checkout_present: false,
            agents_md_bytes: 0,
            agents_md_lines: 0,
            active_process: false,
            active_model: None,
            resuming_bloated_session: false,
            bloated_sessions: Vec::new(),
            floor_min_percent: None,
            claude_accounts_count: 0,
        });
        let oversized =
            is_oversized_agents_md(reachable, result.agents_md_bytes, result.agents_md_lines);
        let floor_bypassed = result.floor_min_percent.is_some()
            && accounts.profiles.iter().any(|profile| {
                profile.host == host
                    && profile.harness == "claude"
                    && matches!(
                        profile.auth_state.as_str(),
                        "stale" | "keychain_locked" | "sign_in_required"
                    )
            });
        if floor_bypassed {
            recommendations.push(Recommendation {
                severity: "urgent",
                host: host.clone(),
                kind: "floor_bypassed",
                title: "Quota safety floor bypassed — unlock Keychain / refresh quota-axi",
                detail: "A configured Claude quota floor has no fresh sign-in evidence.".into(),
                command_hint: Some("quota-axi --allow-keychain-prompt".into()),
            });
        }
        for session in &result.bloated_sessions {
            if session.is_coordinator {
                recommendations.push(Recommendation {
                    severity: if session.bloat_level == "red" {
                        "urgent"
                    } else {
                        "warning"
                    },
                    host: host.clone(),
                    kind: "bloated_coordinator_session",
                    title: "Rotate bloated coordinator session",
                    detail: format!("Coordinator session is {} bytes.", session.size_bytes),
                    command_hint: Some("Start a fresh coordinator session".into()),
                });
            } else if session.size_bytes > 1_572_864 {
                recommendations.push(Recommendation {
                    severity: "warning",
                    host: host.clone(),
                    kind: "bloated_worker_sessions",
                    title: "Trim or start fresh on sessions > 1.5 MiB",
                    detail: format!("Worker session is {} bytes.", session.size_bytes),
                    command_hint: Some("Start a fresh worker session".into()),
                });
            }
        }
        if oversized {
            recommendations.push(Recommendation {
                severity: "warning",
                host: host.clone(),
                kind: "oversized_agents_md",
                title: "Trim coordinator AGENTS.md via progressive disclosure (<= 12 KiB / 100 lines)",
                detail: format!(
                    "AGENTS.md is {} bytes and {} lines.",
                    result.agents_md_bytes, result.agents_md_lines
                ),
                command_hint: None,
            });
        }
        output.push(Mate {
            host,
            role,
            reachable,
            checkout_present: result.checkout_present,
            agents_md_bytes: result.agents_md_bytes,
            agents_md_lines: result.agents_md_lines,
            oversized_agents_md: oversized,
            active_process: result.active_process,
            active_model: result.active_model,
            resuming_bloated_session: result.resuming_bloated_session,
            bloated_sessions: result.bloated_sessions,
            floor_min_percent: result.floor_min_percent,
            floor_bypassed,
            claude_accounts_count: result.claude_accounts_count,
        });
    }
    Report {
        generated_utc: accounts::generated_utc(),
        hosts: output,
        recommendations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLEET: &str = "schema_version: '2'\nrung: 3\nhosts:\n  desk: {profile: station, connection: {kind: local}, capabilities: [core]}\n  lead: {profile: station, connection: {kind: ssh, identity: lead.example}, coordinator_checkout: ~/tools/coordinator}\n  other: {profile: linux-worker, connection: {kind: ssh, identity: other.example}}\n";

    #[test]
    fn only_configured_checkouts_are_probed() -> anyhow::Result<()> {
        assert!(checkouts(None, None).is_empty());
        let fleet = crate::schema::parse(FLEET)?;
        let rows = checkouts(Some(&fleet), None);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0].host.as_str(),
                rows[0].role,
                rows[0].checkout.as_str()
            ),
            ("lead", "coordinator", "~/tools/coordinator")
        );
        assert_eq!(local_checkout(Some(&fleet), None), None);
        Ok(())
    }

    #[test]
    fn environment_applies_to_the_local_host_and_yields_to_configuration() -> anyhow::Result<()> {
        let env = Some("/srv/coordinator");
        let expected = |id: &str| Some((id.to_owned(), "/srv/coordinator".to_owned()));
        assert_eq!(local_checkout(None, env), expected("local"));
        let fleet = crate::schema::parse(FLEET)?;
        assert_eq!(local_checkout(Some(&fleet), env), expected("desk"));
        assert_eq!(checkouts(Some(&fleet), env).len(), 2);
        let configured =
            FLEET.replace("capabilities: [core]", "coordinator_checkout: ~/configured");
        let fleet = crate::schema::parse(&configured)?;
        assert_eq!(
            local_checkout(Some(&fleet), env),
            Some(("desk".into(), "~/configured".into()))
        );
        Ok(())
    }

    #[test]
    fn oversized_agents_md_uses_canonical_l0_budget_and_requires_reachable_host() {
        assert!(!is_oversized_agents_md(
            true,
            L0_BUDGET_BYTES,
            L0_BUDGET_LINES
        ));
        assert!(is_oversized_agents_md(
            true,
            L0_BUDGET_BYTES + 1,
            L0_BUDGET_LINES
        ));
        assert!(is_oversized_agents_md(
            true,
            L0_BUDGET_BYTES,
            L0_BUDGET_LINES + 1
        ));
        assert!(!is_oversized_agents_md(false, 0, 0));
        assert!(!is_oversized_agents_md(
            false,
            L0_BUDGET_BYTES + 1024,
            L0_BUDGET_LINES + 50
        ));
    }
}
