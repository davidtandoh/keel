//! Read-only, bounded profile and sign-in probes across configured hosts.
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::process::Target;
use crate::schema::{AgentHarness, AgentProfile, Connection, Fleet};

pub(crate) const WINDOW_LABELS: [(&str, &str); 19] = [
    ("five_hour", "5h"),
    ("seven_day", "7d"),
    ("weekly", "wk"),
    ("model:fable", "Fable"),
    ("seven_day_opus", "Opus"),
    ("model:opus", "Opus"),
    ("seven_day_sonnet", "Sonnet"),
    ("model:sonnet", "Sonnet"),
    ("gemini_5h", "Gem 5h"),
    ("gemini_weekly", "Gem wk"),
    ("claude_gpt_5h", "Cla 5h"),
    ("claude_gpt_weekly", "Cla wk"),
    ("included_usage", "Incl"),
    ("auto_usage", "Auto"),
    ("grok_bot", "Grok"),
    ("usage:1", "Pro"),
    ("chat", "Chat"),
    ("completions", "Comp"),
    ("premium_interactions", "Prem"),
];

// The remote script emits only allowlisted metadata. Its quota subprocess has
// a four-second deadline and a 64 KiB output cap; the outer host deadline is
// eight seconds so a failed SSH connection cannot stall the fleet report.
const PROBE: &str = r#"
import concurrent.futures, hashlib, itertools, json, os, pathlib, selectors, subprocess, sys, time
home = pathlib.Path(os.environ.get('KEEL_TEST_HOME') or os.environ['HOME'])
spec = json.loads(sys.argv[1]); profiles = spec['profiles']
window_labels = dict(spec['window_labels'])
def regular(path):
    return path.is_file() and not path.is_symlink()
def directory(path):
    return path.is_dir() and not path.is_symlink()
def bounded(path, limit):
    try:
        if regular(path) and path.stat().st_size <= limit:
            return path.read_bytes()
    except OSError: pass
    return b''
def keychain_auth(harness, config_dir, env):
    if harness == 'claude' and config_dir and sys.platform == 'darwin' and not env.get('KEEL_TEST_HOME'):
        svc = 'Claude Code-credentials-' + hashlib.sha256(str(home / config_dir[2:]).encode()).hexdigest()[:8]
        try:
            result = subprocess.run(['security', 'find-generic-password', '-s', svc],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=2, env=env)
            if result.returncode == 44: return 'sign_in_required'
        except (OSError, subprocess.TimeoutExpired): pass
    return 'keychain_locked'
def quota(harness, config_dir):
    env = os.environ.copy()
    if env.get('KEEL_TEST_HOME'):
        env['XDG_CACHE_HOME'] = '/dev/null'; env['TMPDIR'] = '/dev/null'
    env.pop('QUOTA_AXI_MAX_AGE', None)
    key = 'CLAUDE_CONFIG_DIR' if harness == 'claude' else 'CODEX_HOME'
    env.pop(key, None)
    if config_dir: env[key] = str(home / config_dir[2:])
    try:
        proc = subprocess.Popen(['quota-axi','--provider',harness,'--json','--no-credential-refresh'],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env, start_new_session=True)
    except OSError: return ('unavailable', None, [])
    data = bytearray(); deadline = time.monotonic() + 4
    sel = selectors.DefaultSelector(); sel.register(proc.stdout, selectors.EVENT_READ)
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0: return ('unavailable', None, [])
            ready = sel.select(remaining)
            if not ready: return ('unavailable', None, [])
            chunk = os.read(proc.stdout.fileno(), min(8192, 65537-len(data)))
            if not chunk: break
            data.extend(chunk)
            if len(data) > 65536: return ('unavailable', None, [])
        proc.wait(timeout=max(0.001, deadline-time.monotonic()))
        try: report = json.loads(data)
        except (ValueError, UnicodeDecodeError): return ('unavailable', None, [])
        rows = report.get('providers', []) if isinstance(report, dict) else []
        if not isinstance(rows, list): return ('unavailable', None, [])
        for row in rows:
            if not isinstance(row, dict) or row.get('provider') != harness: continue
            pct = None; wins = []
            windows = row.get('windows')
            for w in windows if isinstance(windows, list) else []:
                if isinstance(w, dict) and w.get('shareOf') is None:
                    val = w.get('percentRemaining')
                    if val is None:
                        used = w.get('percentUsed')
                        if type(used) in (int, float) and 0 <= used <= 100: val = 100 - used
                    if type(val) in (int, float) and 0 <= val <= 100:
                        iv = int(round(val))
                        pct = iv if pct is None else min(pct, iv)
                        window_id = w.get('id')
                        label = window_labels.get(window_id) if isinstance(window_id, str) else None
                        if label is not None: wins.append(dict(label=label, remaining_percent=iv))
            state = row.get('state') or {}
            if not isinstance(state, dict): state = {}
            error = json.dumps(row, ensure_ascii=True)[:65536]
            if any(marker in error for marker in ('keychain_access_denied','keychain_unreachable','keychain_prompt_required','keychain_access_required')): return (keychain_auth(harness, config_dir, env), pct, wins)
            if 'expired_refreshable' in error: return ('refresh_required', pct, wins)
            if state.get('stale') is True or row.get('stale') is True: return ('stale', pct, wins)
            status = state.get('status') or row.get('status')
            if row.get('notSetUp') or status in ('auth_required','notSetUp','credentials_missing','expired') or any(marker in error for marker in ('credentials_missing','expired','auth_required','notSetUp')): return ('sign_in_required', pct, wins)
            if status in ('fresh','ok'): return ('signed_in', pct, wins)
        return ('unavailable', None, [])
    except (OSError, subprocess.TimeoutExpired): return ('unavailable', None, [])
    finally:
        sel.close()
        if proc.poll() is None:
            proc.kill(); proc.wait()
def aqua_receipt(profile_id):
    path = home / '.local' / 'state' / 'keel' / 'accounts' / 'latest.json'
    raw = bounded(path, 65536)
    if not raw: return None
    try: data = json.loads(raw)
    except (ValueError, UnicodeDecodeError): return None
    if not isinstance(data, dict) or data.get('version') != 1: return None
    ts = data.get('timestamp')
    now = time.time()
    if type(ts) not in (int, float) or now - ts > 900 or ts - now > 60: return None
    profiles_map = data.get('profiles')
    if not isinstance(profiles_map, dict): return None
    entry = profiles_map.get(profile_id)
    if not isinstance(entry, dict) or entry.get('auth_state') != 'signed_in': return None
    pct = entry.get('remaining_percent')
    if pct is not None and (type(pct) is not int or not (0 <= pct <= 100)): pct = None
    wins = []
    for w in (entry.get('windows') or [])[:12]:
        if isinstance(w, dict) and isinstance(w.get('label'), str) and type(w.get('remaining_percent')) is int and 0 <= w['remaining_percent'] <= 100:
            wins.append(dict(label=w['label'][:32], remaining_percent=w['remaining_percent']))
    return ('signed_in', pct, wins)
def inspect(profile, alternates, declared):
    harness = profile['harness']; config = profile.get('config_dir')
    path = home / (config[2:] if config else ('.claude' if harness == 'claude' else '.codex'))
    exists = directory(path)
    instruction = path / ('CLAUDE.md' if harness == 'claude' else 'AGENTS.md')
    source = bounded(instruction, 131072)
    try: instruction_size = instruction.stat().st_size if regular(instruction) else 0
    except OSError: instruction_size = 0
    settings_file = 'settings.json' if harness == 'claude' else 'config.toml'
    settings = bounded(path / settings_file, 131072).lower()
    rules = path / 'rules'; md_count = 0
    if directory(rules):
        try: md_count = sum(1 for item in itertools.islice(rules.iterdir(), 256) if item.suffix == '.md' and regular(item))
        except OSError: pass
    alternate = [name for name in alternates if name not in declared]
    drift = bool(config and not exists and alternate)
    pak = bool(profile.get('sync_pak', True) and exists and b'agent-kit' not in source)
    trace = not profile.get('trace_export', True) or (b'otlp' in settings or b'trac' in settings or b'otel' in settings)
    auth, remaining_percent, windows = ('missing_profile', None, []) if config and not exists else quota(harness, config)
    if auth == 'keychain_locked':
        receipt = aqua_receipt(profile['id'])
        if receipt is not None:
            auth, remaining_percent, windows = receipt
    command = None
    if auth == 'keychain_locked':
        command = ('CLAUDE_CONFIG_DIR=' + config + ' ' if config and harness == 'claude' else '') + 'quota-axi --allow-keychain-prompt'
    elif auth == 'refresh_required':
        command = ((('CLAUDE_CONFIG_DIR' if harness == 'claude' else 'CODEX_HOME') + '=' + config + ' ') if config else '') + ('claude auth status' if harness == 'claude' else 'codex login status')
    elif auth == 'sign_in_required':
        command = ((('CLAUDE_CONFIG_DIR' if harness == 'claude' else 'CODEX_HOME') + '=' + config + ' ') if config else '') + ('claude /login' if harness == 'claude' else 'codex login')
    elif auth == 'missing_profile':
        command = 'mkdir -p ' + config + ' && ' + ('CLAUDE_CONFIG_DIR' if harness == 'claude' else 'CODEX_HOME') + '=' + config + ' ' + ('claude /login' if harness == 'claude' else harness + ' login')
    elif pak:
        command = 'keel method sync --source . --harness ' + harness + ' --target-dir ' + (config or ('~/.' + harness))
    return dict(id=profile['id'], harness=harness, label=profile['label'], config_dir=config,
        exists=exists, rules_md_count=md_count, instruction_bytes=instruction_size, trace_aligned=trace,
        alternate_dirs=alternate[:16], path_drift=drift, pak_drifted=pak, auth_state=auth,
        remaining_percent=remaining_percent, windows=windows,
        floor_untrusted=auth == 'stale', needs_attention=auth in ('sign_in_required','keychain_locked','refresh_required','stale','missing_profile') or drift or pak or not trace,
        recovery_command=command)
try:
    alternates = sorted(p.name for p in itertools.islice(home.iterdir(), 512) if directory(p) and (p.name.startswith('.claude-') or p.name.startswith('.claude_')))
except OSError: alternates = []
declared = set(p['config_dir'][2:] for p in profiles if p.get('config_dir'))
if spec['auto']:
    for name in alternates[:14]:
        profiles.append(dict(id='claude-'+name[8:], harness='claude', label=name, config_dir='~/'+name,
            sync_pak=True, trace_export=True, dataset_export=True))
    declared.update(alternates)
with concurrent.futures.ThreadPoolExecutor(max_workers=min(16,len(profiles))) as pool:
    results = list(pool.map(lambda p: inspect(p, alternates, declared), profiles))
print(json.dumps(results, sort_keys=True))
"#;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AccountWindow {
    pub label: String,
    pub remaining_percent: u8,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProfileCheck {
    pub host: String,
    pub id: String,
    pub harness: String,
    pub label: String,
    pub config_dir: Option<String>,
    pub exists: bool,
    pub rules_md_count: usize,
    pub instruction_bytes: usize,
    pub trace_aligned: bool,
    pub alternate_dirs: Vec<String>,
    pub path_drift: bool,
    pub pak_drifted: bool,
    pub auth_state: String,
    #[serde(default)]
    pub remaining_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<AccountWindow>,
    pub floor_untrusted: bool,
    pub needs_attention: bool,
    pub recovery_command: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct HostCheck {
    pub host: String,
    pub reachable: bool,
}

#[derive(Default, Serialize)]
pub struct Summary {
    pub total_checks: usize,
    pub signed_in: usize,
    pub sign_in_required: usize,
    pub keychain_locked: usize,
    pub refresh_required: usize,
    pub stale: usize,
    pub missing_profile: usize,
    pub path_drift: usize,
    pub pak_drifted: usize,
}

#[derive(Serialize)]
pub struct Report {
    pub generated_utc: String,
    pub summary: Summary,
    pub profiles: Vec<ProfileCheck>,
    pub hosts: Vec<HostCheck>,
}

pub(crate) fn generated_utc() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    crate::utc::format_timestamp((i64::try_from(seconds).unwrap_or(i64::MAX), 0))
        .unwrap_or_default()
}

pub(crate) fn python(target: Target<'_>, script: &str, arg: &str) -> Option<Vec<u8>> {
    target
        .shell("exec python3 -B -c \"$1\" \"$2\"", &[script, arg], 8)
        .ok()
}

pub(crate) fn synthetic() -> Vec<AgentProfile> {
    [AgentHarness::Claude, AgentHarness::Codex]
        .into_iter()
        .map(|harness| {
            let name = match harness {
                AgentHarness::Claude => "claude",
                AgentHarness::Codex => "codex",
            };
            AgentProfile {
                id: format!("{name}-default"),
                harness,
                label: format!("{name} default"),
                config_dir: None,
                sync_pak: true,
                trace_export: true,
                dataset_export: true,
            }
        })
        .collect()
}

pub fn collect(fleet: Option<&Fleet>) -> Report {
    let defaults = synthetic();
    let profiles = fleet
        .filter(|fleet| !fleet.agent_profiles.is_empty())
        .map_or(defaults.as_slice(), |fleet| fleet.agent_profiles.as_slice());
    let specs = serde_json::json!({
        "profiles": profiles,
        "auto": fleet.is_none_or(|fleet| fleet.agent_profiles.is_empty()),
        "window_labels": WINDOW_LABELS,
    })
    .to_string();
    let hosts: Vec<_> = fleet.map_or_else(
        || vec![("local", Target::local())],
        |fleet| {
            fleet
                .hosts
                .iter()
                .map(|(id, host)| {
                    (
                        id.as_str(),
                        match &host.connection {
                            Connection::Local {} => Target::local(),
                            Connection::Ssh { identity } => Target::ssh(identity),
                        },
                    )
                })
                .collect()
        },
    );
    let mut reports = thread::scope(|scope| {
        let specs = &specs;
        let mut handles = Vec::new();
        for (id, target) in &hosts {
            handles.push(scope.spawn(move || {
                let result = python(*target, PROBE, specs);
                let checks = result
                    .as_deref()
                    .and_then(|bytes| serde_json::from_slice::<Vec<serde_json::Value>>(bytes).ok());
                (id.to_string(), checks)
            }));
        }
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect::<Vec<_>>()
    });
    reports.sort_by(|a, b| a.0.cmp(&b.0));
    let mut all = Vec::new();
    let mut host_checks = Vec::new();
    for (host, result) in reports {
        host_checks.push(HostCheck {
            host: host.clone(),
            reachable: result.is_some(),
        });
        if let Some(values) = result {
            for mut value in values {
                value["host"] = serde_json::Value::String(host.clone());
                if let Ok(check) = serde_json::from_value::<ProfileCheck>(value) {
                    all.push(check);
                }
            }
        } else {
            for profile in profiles {
                let harness = match profile.harness {
                    AgentHarness::Claude => "claude",
                    AgentHarness::Codex => "codex",
                };
                all.push(ProfileCheck {
                    host: host.clone(),
                    id: profile.id.clone(),
                    harness: harness.into(),
                    label: profile.label.clone(),
                    config_dir: profile.config_dir.clone(),
                    exists: false,
                    rules_md_count: 0,
                    instruction_bytes: 0,
                    trace_aligned: false,
                    alternate_dirs: Vec::new(),
                    path_drift: false,
                    pak_drifted: false,
                    auth_state: "unavailable".into(),
                    remaining_percent: None,
                    windows: Vec::new(),
                    floor_untrusted: false,
                    needs_attention: true,
                    recovery_command: None,
                });
            }
        }
    }
    let mut summary = Summary {
        total_checks: all.len(),
        ..Summary::default()
    };
    for check in &all {
        match check.auth_state.as_str() {
            "signed_in" => summary.signed_in += 1,
            "sign_in_required" => summary.sign_in_required += 1,
            "keychain_locked" => summary.keychain_locked += 1,
            "refresh_required" => summary.refresh_required += 1,
            "stale" => summary.stale += 1,
            "missing_profile" => summary.missing_profile += 1,
            _ => (),
        }
        summary.path_drift += usize::from(check.path_drift);
        summary.pak_drifted += usize::from(check.pak_drifted);
    }
    Report {
        generated_utc: generated_utc(),
        summary,
        profiles: all,
        hosts: host_checks,
    }
}
