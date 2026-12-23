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
def method_aligned(expected, source):
    lines = [line.rstrip(b'\r') for line in source.split(b'\n')]
    digest = expected.get('sha256')
    def matches(body): return digest is None or hashlib.sha256(b'\n'.join(body)).hexdigest() == digest
    for begin, end in expected['markers']:
        begin, end = begin.encode(), end.encode()
        if lines.count(begin) == 1 and lines.count(end) == 1 and lines.index(begin) < lines.index(end):
            return matches(lines[lines.index(begin)+1:lines.index(end)])
    return digest is not None and matches(source.rstrip(b'\r\n').replace(b'\r\n', b'\n').split(b'\n'))
def inspect(profile, alternates, declared):
    harness = profile['harness']; config = profile.get('config_dir')
    path = home / (config[2:] if config else ('.claude' if harness == 'claude' else '.codex'))
    exists = directory(path)
    instruction = path / ('CLAUDE.md' if harness == 'claude' else 'AGENTS.md')
    source = bounded(instruction, (spec.get('method') or {}).get('read_limit', 131072))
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
    expected = (spec.get('method') or {}).get(harness)
    pak = bool(expected and profile.get('sync_method', False) and exists and not method_aligned(expected, source))
    tracing_configured = bool(spec.get('tracing_configured', False))
    trace = (not tracing_configured) or (not profile.get('trace_export', True)) or (b'otlp' in settings or b'trac' in settings or b'otel' in settings)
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
            sync_method=False, trace_export=True, dataset_export=True))
    declared.update(alternates)
with concurrent.futures.ThreadPoolExecutor(max_workers=min(16,len(profiles))) as pool:
    results = list(pool.map(lambda p: inspect(p, alternates, declared), profiles))
print(json.dumps(results, sort_keys=True))
"#;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AccountRemediation {
    pub action_id: String,
    pub label: String,
    pub run_host: String,
    pub interactive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_hint: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub action_params: serde_json::Value,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<AccountRemediation>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RefreshOutcome {
    pub host: String,
    pub profile_id: String,
    pub provider: String,
    pub status: &'static str,
    pub auth_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<u8>,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct GuidedAuthInstruction {
    pub host: String,
    pub profile_id: String,
    pub provider: String,
    pub auth_state: String,
    pub run_host: String,
    pub interactive: bool,
    pub steps: Vec<String>,
    pub command_hint: String,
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
                sync_method: false,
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
    let tracing_configured = fleet.is_some_and(|fleet| fleet.topology.tracing.is_some());
    let specs = serde_json::json!({
        "profiles": profiles,
        "auto": fleet.is_none_or(|fleet| fleet.agent_profiles.is_empty()),
        "window_labels": WINDOW_LABELS,
        "tracing_configured": tracing_configured,
        "method": crate::method_sync::expectations(fleet),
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
                if let Ok(mut check) = serde_json::from_value::<ProfileCheck>(value) {
                    check.remediation = remediation_for_profile(&check);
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
                    trace_aligned: true,
                    alternate_dirs: Vec::new(),
                    path_drift: false,
                    pak_drifted: false,
                    auth_state: "unavailable".into(),
                    remaining_percent: None,
                    windows: Vec::new(),
                    floor_untrusted: false,
                    needs_attention: true,
                    recovery_command: None,
                    remediation: None,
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

fn valid_profile_config_dir(config_dir: &str) -> bool {
    config_dir.starts_with("~/")
        && !config_dir.contains("..")
        && !config_dir.bytes().any(|b| b.is_ascii_control())
}

fn env_prefix(provider: &str, config_dir: Option<&str>) -> String {
    let Some(dir) = config_dir.filter(|d| !d.is_empty()) else {
        return String::new();
    };
    match provider {
        "claude" => format!("CLAUDE_CONFIG_DIR={dir} "),
        "codex" => format!("CODEX_HOME={dir} "),
        _ => String::new(),
    }
}

fn refresh_command_hint(provider: &str, config_dir: Option<&str>) -> String {
    let prefix = env_prefix(provider, config_dir);
    format!("{prefix}quota-axi --provider {provider} --json")
}

fn guided_command_hint(provider: &str, auth_state: &str, config_dir: Option<&str>) -> String {
    let prefix = env_prefix(provider, config_dir);
    match auth_state {
        "keychain_locked" => {
            if provider == "claude" && config_dir.is_some() {
                format!("{prefix}quota-axi --allow-keychain-prompt")
            } else {
                "quota-axi --allow-keychain-prompt".to_owned()
            }
        }
        "missing_profile" => {
            let dir = config_dir.unwrap_or(match provider {
                "claude" => "~/.claude",
                "codex" => "~/.codex",
                _ => "~",
            });
            let login = if provider == "claude" {
                "claude /login".to_owned()
            } else {
                format!("{provider} login")
            };
            format!("mkdir -p {dir} && {prefix}{login}")
        }
        _ => {
            let login = if provider == "claude" {
                "claude /login".to_owned()
            } else {
                format!("{provider} login")
            };
            format!("{prefix}{login}")
        }
    }
}

pub fn action_params_for_profile(profile: &ProfileCheck) -> serde_json::Value {
    serde_json::json!({
        "host": profile.host,
        "profile_id": profile.id,
        "provider": profile.harness,
        "auth_state": profile.auth_state,
        "config_dir": profile.config_dir,
    })
}

pub fn remediation_for_profile(profile: &ProfileCheck) -> Option<AccountRemediation> {
    let params = action_params_for_profile(profile);
    match profile.auth_state.as_str() {
        "refresh_required" | "token_refresh" | "expired_refreshable" | "stale" => {
            Some(AccountRemediation {
                action_id: "account.refresh_token".into(),
                label: "Refresh quota token".into(),
                run_host: profile.host.clone(),
                interactive: false,
                command_hint: Some(refresh_command_hint(
                    &profile.harness,
                    profile.config_dir.as_deref(),
                )),
                action_params: params,
            })
        }
        "keychain_locked" => Some(AccountRemediation {
            action_id: "account.guided_auth".into(),
            label: "Unlock keychain and sign in".into(),
            run_host: profile.host.clone(),
            interactive: true,
            command_hint: profile.recovery_command.clone().or_else(|| {
                Some(guided_command_hint(
                    &profile.harness,
                    &profile.auth_state,
                    profile.config_dir.as_deref(),
                ))
            }),
            action_params: params,
        }),
        "sign_in_required" | "missing_profile" => Some(AccountRemediation {
            action_id: "account.guided_auth".into(),
            label: if profile.auth_state == "missing_profile" {
                "Create profile and sign in".into()
            } else {
                "Sign in via provider CLI".into()
            },
            run_host: profile.host.clone(),
            interactive: true,
            command_hint: profile.recovery_command.clone().or_else(|| {
                Some(guided_command_hint(
                    &profile.harness,
                    &profile.auth_state,
                    profile.config_dir.as_deref(),
                ))
            }),
            action_params: params,
        }),
        "signed_in" if profile.floor_untrusted => Some(AccountRemediation {
            action_id: "account.refresh_token".into(),
            label: "Refresh quota token".into(),
            run_host: profile.host.clone(),
            interactive: false,
            command_hint: Some(refresh_command_hint(
                &profile.harness,
                profile.config_dir.as_deref(),
            )),
            action_params: params,
        }),
        "signed_in" if profile.path_drift || profile.pak_drifted => Some(AccountRemediation {
            action_id: "fleet.sync_preview".into(),
            label: "Preview fleet sync".into(),
            run_host: profile.host.clone(),
            interactive: false,
            command_hint: profile.recovery_command.clone(),
            action_params: params,
        }),
        _ => None,
    }
}

const REFRESH_SCRIPT: &str = r#"
import json, os, pathlib, selectors, subprocess, sys, time
provider = sys.argv[1]
config_dir = sys.argv[2]
home = pathlib.Path(os.environ.get('KEEL_TEST_HOME') or os.environ['HOME'])
env = os.environ.copy()
if env.get('KEEL_TEST_HOME'):
    env['XDG_CACHE_HOME'] = '/dev/null'
env.pop('QUOTA_AXI_MAX_AGE', None)
if config_dir and provider in ('claude', 'codex'):
    key = 'CLAUDE_CONFIG_DIR' if provider == 'claude' else 'CODEX_HOME'
    env[key] = str(home / config_dir[2:])
try:
    proc = subprocess.Popen(['quota-axi', '--provider', provider, '--json'],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env, start_new_session=True)
except OSError:
    print(json.dumps({'auth_state': 'unavailable', 'remaining_percent': None}))
    sys.exit(0)
data = bytearray()
deadline = time.monotonic() + 7
sel = selectors.DefaultSelector()
sel.register(proc.stdout, selectors.EVENT_READ)
try:
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not sel.select(remaining):
            print(json.dumps({'auth_state': 'unavailable', 'remaining_percent': None}))
            sys.exit(0)
        chunk = os.read(proc.stdout.fileno(), min(8192, 65537 - len(data)))
        if not chunk:
            break
        data.extend(chunk)
        if len(data) > 65536:
            print(json.dumps({'auth_state': 'unavailable', 'remaining_percent': None}))
            sys.exit(0)
    proc.wait(timeout=max(0.001, deadline - time.monotonic()))
    report = json.loads(data)
    rows = report.get('providers', []) if isinstance(report, dict) else []
    for row in rows:
        if not isinstance(row, dict) or row.get('provider') != provider:
            continue
        pct = None
        for w in row.get('windows') or []:
            if isinstance(w, dict) and w.get('shareOf') is None:
                val = w.get('percentRemaining')
                if val is None:
                    used = w.get('percentUsed')
                    if type(used) in (int, float) and 0 <= used <= 100:
                        val = 100 - used
                if type(val) in (int, float) and 0 <= val <= 100:
                    iv = int(round(val))
                    pct = iv if pct is None else min(pct, iv)
        state = row.get('state') or {}
        if not isinstance(state, dict):
            state = {}
        err = json.dumps(row, ensure_ascii=True)[:65536]
        if any(m in err for m in ('keychain_access_denied', 'keychain_unreachable', 'keychain_prompt_required', 'keychain_access_required')):
            print(json.dumps({'auth_state': 'keychain_locked', 'remaining_percent': pct}))
            sys.exit(0)
        if 'expired_refreshable' in err:
            print(json.dumps({'auth_state': 'refresh_required', 'remaining_percent': pct}))
            sys.exit(0)
        if state.get('stale') is True or row.get('stale') is True:
            print(json.dumps({'auth_state': 'stale', 'remaining_percent': pct}))
            sys.exit(0)
        status = state.get('status') or row.get('status')
        if row.get('notSetUp') or status in ('auth_required', 'notSetUp', 'credentials_missing', 'expired'):
            print(json.dumps({'auth_state': 'sign_in_required', 'remaining_percent': pct}))
            sys.exit(0)
        if status in ('fresh', 'ok'):
            print(json.dumps({'auth_state': 'signed_in', 'remaining_percent': pct}))
            sys.exit(0)
    print(json.dumps({'auth_state': 'unavailable', 'remaining_percent': None}))
except (OSError, ValueError, UnicodeDecodeError, subprocess.TimeoutExpired):
    print(json.dumps({'auth_state': 'unavailable', 'remaining_percent': None}))
finally:
    sel.close()
    if proc.poll() is None:
        proc.kill()
        proc.wait()
"#;

#[derive(Deserialize)]
struct RefreshProbeOutput {
    auth_state: String,
    remaining_percent: Option<u8>,
}

/// Trigger a non-interactive, keychain-safe token/quota refresh for one profile without printing tokens.
pub fn refresh_profile_token(
    fleet: Option<&Fleet>,
    host_id: &str,
    provider: &str,
    config_dir: Option<&str>,
    profile_id: &str,
) -> anyhow::Result<RefreshOutcome> {
    let provider = crate::schema::quota_provider_id(provider)
        .ok_or_else(|| anyhow::anyhow!("unsupported quota provider"))?;
    if let Some(dir) = config_dir {
        anyhow::ensure!(valid_profile_config_dir(dir), "invalid profile config_dir");
    }
    let target = match fleet {
        Some(fleet) => {
            let host = fleet
                .hosts
                .get(host_id)
                .ok_or_else(|| anyhow::anyhow!("unknown host '{host_id}'"))?;
            match &host.connection {
                Connection::Local {} => Target::local(),
                Connection::Ssh { identity } => Target::ssh(identity),
            }
        }
        None => {
            anyhow::ensure!(host_id == "local", "unknown host '{host_id}'");
            Target::local()
        }
    };
    let Some(bytes) = target
        .shell(
            "exec python3 -B -c \"$1\" \"$2\" \"$3\"",
            &[REFRESH_SCRIPT, provider, config_dir.unwrap_or("")],
            10,
        )
        .ok()
    else {
        return Ok(RefreshOutcome {
            host: host_id.to_owned(),
            profile_id: profile_id.to_owned(),
            provider: provider.to_owned(),
            status: "unavailable",
            auth_state: "unavailable".into(),
            remaining_percent: None,
            detail: format!("Host {host_id} did not return a refresh probe result."),
        });
    };
    let parsed: RefreshProbeOutput = serde_json::from_slice(&bytes).unwrap_or(RefreshProbeOutput {
        auth_state: "unavailable".into(),
        remaining_percent: None,
    });
    let auth_state = match parsed.auth_state.as_str() {
        "signed_in" | "keychain_locked" | "refresh_required" | "stale" | "sign_in_required" => {
            parsed.auth_state
        }
        _ => "unavailable".into(),
    };
    let status = match auth_state.as_str() {
        "signed_in" => "refreshed",
        "sign_in_required" | "keychain_locked" => "auth_required",
        _ => "unavailable",
    };
    let detail = match auth_state.as_str() {
        "signed_in" => "Profile quota and credentials refreshed.".into(),
        "keychain_locked" => {
            "Keychain is locked; run guided unlock in an interactive terminal.".into()
        }
        "sign_in_required" => {
            "Interactive provider sign-in is required before token refresh can succeed.".into()
        }
        "refresh_required" | "stale" => {
            "Token refresh did not yield fresh evidence; check provider CLI.".into()
        }
        _ => "Quota probe is currently unavailable.".into(),
    };
    Ok(RefreshOutcome {
        host: host_id.to_owned(),
        profile_id: profile_id.to_owned(),
        provider: provider.to_owned(),
        status,
        auth_state,
        remaining_percent: parsed.remaining_percent.filter(|pct| *pct <= 100),
        detail,
    })
}

/// Build non-destructive terminal sign-in or keychain-unlock instructions for an interactive profile.
pub fn guided_auth_instructions(
    host: &str,
    profile_id: &str,
    provider: &str,
    auth_state: &str,
    config_dir: Option<&str>,
) -> anyhow::Result<GuidedAuthInstruction> {
    let provider = crate::schema::quota_provider_id(provider)
        .ok_or_else(|| anyhow::anyhow!("unsupported quota provider"))?;
    if let Some(dir) = config_dir {
        anyhow::ensure!(valid_profile_config_dir(dir), "invalid profile config_dir");
    }
    let command_hint = guided_command_hint(provider, auth_state, config_dir);
    let steps = match auth_state {
        "keychain_locked" => vec![
            format!("Open an interactive terminal or Keychain Access on host {host}."),
            format!("Run {command_hint} and approve Always Allow on the macOS Keychain prompt."),
            "Refresh Accounts in Keel to confirm the profile returns to signed_in.".into(),
        ],
        "missing_profile" => vec![
            format!("Open an interactive terminal on host {host}."),
            format!("Run {command_hint} to create the declared directory and sign in."),
            "Refresh Accounts in Keel to confirm the profile returns to signed_in.".into(),
        ],
        _ => vec![
            format!("Open an interactive terminal on host {host}."),
            format!("Run {command_hint} and complete the provider login flow."),
            "Refresh Accounts in Keel to confirm the profile returns to signed_in.".into(),
        ],
    };
    Ok(GuidedAuthInstruction {
        host: host.to_owned(),
        profile_id: profile_id.to_owned(),
        provider: provider.to_owned(),
        auth_state: auth_state.to_owned(),
        run_host: host.to_owned(),
        interactive: true,
        steps,
        command_hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guided_auth_and_remediation_metadata_separate_interactive_from_refresh() {
        let locked = ProfileCheck {
            host: "local".into(),
            id: "work".into(),
            harness: "claude".into(),
            label: "Work".into(),
            config_dir: Some("~/.claude-work".into()),
            exists: true,
            rules_md_count: 1,
            instruction_bytes: 100,
            trace_aligned: true,
            alternate_dirs: Vec::new(),
            path_drift: false,
            pak_drifted: true,
            auth_state: "keychain_locked".into(),
            remaining_percent: None,
            windows: Vec::new(),
            floor_untrusted: false,
            needs_attention: true,
            recovery_command: Some(
                "CLAUDE_CONFIG_DIR=~/.claude-work quota-axi --allow-keychain-prompt".into(),
            ),
            remediation: None,
        };
        let locked_rem = remediation_for_profile(&locked).unwrap();
        assert_eq!(locked_rem.action_id, "account.guided_auth");
        assert!(locked_rem.interactive);
        assert_eq!(locked_rem.run_host, "local");

        let mut refresh = locked;
        refresh.auth_state = "refresh_required".into();
        refresh.recovery_command = None;
        let refresh_rem = remediation_for_profile(&refresh).unwrap();
        assert_eq!(refresh_rem.action_id, "account.refresh_token");
        assert!(!refresh_rem.interactive);

        let guided = guided_auth_instructions(
            "local",
            "work",
            "claude",
            "keychain_locked",
            Some("~/.claude-work"),
        )
        .unwrap();
        assert!(guided.interactive);
        assert!(
            guided
                .command_hint
                .contains("quota-axi --allow-keychain-prompt")
        );
        assert!(!guided.steps.is_empty());

        let unknown = refresh_profile_token(None, "missing-host", "claude", None, "work");
        assert!(unknown.is_err());
    }
}
