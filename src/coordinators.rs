//! Read-only coordinator checkout and session hygiene.
use std::thread;

use serde::{Deserialize, Serialize};

use crate::accounts;
use crate::process::Target;
use crate::schema::{Capability, Connection, Fleet};

const PROBE: &str = r#"
import heapq, itertools, json, os, pathlib, re, selectors, subprocess, sys, time
spec = json.loads(sys.argv[1]); home = pathlib.Path(os.environ.get('KEEL_TEST_HOME') or os.environ['HOME'])
raw = spec['checkout'] or '~/workspace/firstmate'
checkout = home / raw[2:] if raw.startswith('~/') else pathlib.Path(raw)
def directory(path): return path.is_dir() and not path.is_symlink()
def regular(path): return path.is_file() and not path.is_symlink()
def read(path, limit):
    try:
        if regular(path) and path.stat().st_size <= limit: return path.read_bytes()
    except OSError: pass
    return b''
present = directory(checkout)
agents = read(checkout / 'AGENTS.md', 131072) if present else b''
try: agents_size = (checkout / 'AGENTS.md').stat().st_size if regular(checkout / 'AGENTS.md') else 0
except OSError: agents_size = 0
accounts = checkout / 'config/claude-accounts'; account_count = 0
if directory(accounts):
    try: account_count = sum(1 for p in itertools.islice(accounts.iterdir(), 128) if regular(p))
    except OSError: pass
dispatch = read(checkout / 'config/crew-dispatch.json', 131072) if present else b''
floors = []
try:
    obj = json.loads(dispatch)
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
    scan(obj)
except (ValueError, RecursionError): pass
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
        if str(checkout) not in line or not any(word in line.lower() for word in ('firstmate','claude','codex')): continue
        if 'python3 -c' in line or 'keel-probe' in line: continue
        active = True
        token = re.search(r'(?<![a-z])(opus|fable|sonnet|codex)(?![a-z])', line.lower())
        if token: model = token.group(1)
        resumed = re.search(r'--resume\s+([A-Za-z0-9-]{8,64})', line)
        if resumed: resume_id = resumed.group(1)
        break
except (OSError, subprocess.TimeoutExpired): pass
seen = 0; recent = []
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
                    coordinator = 'firstmate' in slug.lower() or checkout.name.lower() in slug.lower()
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
    let local_checkout = crate::sessions::home().ok().is_some_and(|home| {
        std::fs::symlink_metadata(home.join("workspace/firstmate"))
            .is_ok_and(|metadata| metadata.is_dir())
    });
    let mut hosts: Vec<_> = fleet.map_or_else(
        || {
            if local_checkout {
                vec![("local", "firstmate", Target::local(), None)]
            } else {
                Vec::new()
            }
        },
        |fleet| {
            fleet
                .hosts
                .iter()
                .filter_map(|(id, host)| {
                    let first = host.capabilities.contains(&Capability::Firstmate);
                    let second = host.capabilities.contains(&Capability::SecondMate);
                    let local = matches!(host.connection, Connection::Local {});
                    if !first
                        && !second
                        && !(local && (host.coordinator_checkout.is_some() || local_checkout))
                    {
                        return None;
                    }
                    let target = match &host.connection {
                        Connection::Local {} => Target::local(),
                        Connection::Ssh { identity } => Target::ssh(identity),
                    };
                    Some((
                        id.as_str(),
                        if first || (!second && local) {
                            "firstmate"
                        } else {
                            "second-mate"
                        },
                        target,
                        host.coordinator_checkout.as_deref(),
                    ))
                })
                .collect()
        },
    );
    if local_checkout
        && fleet.is_some_and(|fleet| {
            !fleet
                .hosts
                .values()
                .any(|host| matches!(host.connection, Connection::Local {}))
        })
    {
        hosts.push(("local", "firstmate", Target::local(), None));
    }
    let claude_dirs: Vec<_> = fleet
        .into_iter()
        .flat_map(|fleet| &fleet.agent_profiles)
        .filter(|profile| profile.harness == crate::schema::AgentHarness::Claude)
        .filter_map(|profile| profile.config_dir.as_deref())
        .collect();
    let mut mates = thread::scope(|scope| {
        let claude_dirs = &claude_dirs;
        let mut handles = Vec::new();
        for (id, role, target, checkout) in &hosts {
            handles.push(scope.spawn(move || {
                let arg = serde_json::json!({"checkout": checkout, "claude_dirs": claude_dirs});
                let result = accounts::python(*target, PROBE, &arg.to_string())
                    .and_then(|bytes| serde_json::from_slice::<ProbeResult>(&bytes).ok());
                (id.to_string(), role.to_string(), result)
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
        let oversized = result.agents_md_bytes > 12_288 || result.agents_md_lines > 150;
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
                    kind: "bloated_captain_session",
                    title: "Rotate bloated coordinator session",
                    detail: format!("Coordinator session is {} bytes.", session.size_bytes),
                    command_hint: Some("Start a fresh coordinator session".into()),
                });
            } else if session.size_bytes > 1_572_864 {
                recommendations.push(Recommendation {
                    severity: "warning",
                    host: host.clone(),
                    kind: "bloated_crewmate_sessions",
                    title: "Trim or start fresh on sessions > 1.5 MiB",
                    detail: format!("Crewmate session is {} bytes.", session.size_bytes),
                    command_hint: Some("Start a fresh crewmate session".into()),
                });
            }
        }
        if oversized {
            recommendations.push(Recommendation {
                severity: "warning",
                host: host.clone(),
                kind: "oversized_agents_md",
                title: "Trim coordinator AGENTS.md via progressive disclosure (< 12 KiB)",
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
