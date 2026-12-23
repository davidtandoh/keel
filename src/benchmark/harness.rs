//! Harness adapters, local-check command policy, and stream parsing (Spec 55).
use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Supported coding-agent harnesses for Personal Model Benchmarks v1.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HarnessKind {
    Claude,
    Codex,
}

impl HarnessKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Some(Self::Claude),
            "codex" | "codex-cli" => Some(Self::Codex),
            _ => None,
        }
    }

    pub fn sign_in_command(self) -> &'static str {
        match self {
            Self::Claude => "claude login",
            Self::Codex => "codex login",
        }
    }

    pub fn config_dir_env(self) -> &'static str {
        match self {
            Self::Claude => "CLAUDE_CONFIG_DIR",
            Self::Codex => "CODEX_HOME",
        }
    }

    pub fn api_key_env(self) -> &'static str {
        match self {
            Self::Claude => "ANTHROPIC_API_KEY",
            Self::Codex => "OPENAI_API_KEY",
        }
    }

    pub fn capabilities(self) -> HarnessCapabilities {
        match self {
            Self::Claude => HarnessCapabilities {
                harness: self,
                no_session_persistence_flag: "--no-session-persistence",
                mcp_disabled: true,
                enforces_cost_cap: true,
                cost_label: "enforced",
                sign_in_command: self.sign_in_command(),
            },
            Self::Codex => HarnessCapabilities {
                harness: self,
                no_session_persistence_flag: "--ephemeral",
                mcp_disabled: false,
                enforces_cost_cap: false,
                cost_label: "Time-limited. This harness does not cap cost.",
                sign_in_command: self.sign_in_command(),
            },
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct HarnessCapabilities {
    pub harness: HarnessKind,
    pub no_session_persistence_flag: &'static str,
    pub mcp_disabled: bool,
    pub enforces_cost_cap: bool,
    pub cost_label: &'static str,
    pub sign_in_command: &'static str,
}

/// Overridable prefix fallback table for choosing a harness when neither
/// `--harness` nor local session history names one.
const MODEL_PREFIX_TABLE: &[(&str, HarnessKind)] = &[
    ("claude-", HarnessKind::Claude),
    ("opus", HarnessKind::Claude),
    ("sonnet", HarnessKind::Claude),
    ("haiku", HarnessKind::Claude),
    ("gpt-", HarnessKind::Codex),
    ("codex", HarnessKind::Codex),
    ("o1-", HarnessKind::Codex),
    ("o3-", HarnessKind::Codex),
    ("o4-", HarnessKind::Codex),
];

/// Four-step harness precedence from Spec 55:
/// 1. explicit `--harness`
/// 2. harness that already ran this model in local history
/// 3. prefix match in the fallback table
/// 4. baseline's harness
pub fn choose_harness(
    model: &str,
    explicit: Option<HarnessKind>,
    history_harness: Option<HarnessKind>,
    baseline_harness: HarnessKind,
) -> HarnessKind {
    if let Some(h) = explicit {
        return h;
    }
    if let Some(h) = history_harness {
        return h;
    }
    let lower = model.trim().to_ascii_lowercase();
    for &(prefix, harness) in MODEL_PREFIX_TABLE {
        if lower.starts_with(prefix) {
            return harness;
        }
    }
    baseline_harness
}

/// Fixed prefix prepended to every task prompt on both sides (Spec 55 + Lane 0 v7 guidance).
pub const PROMPT_PREFIX: &str = "Make the change described below. Tests you cannot see will check the result.\n\nUse Read, Edit, Write, Grep, and Glob for all file reading, searching, and editing. Do NOT use bash heredocs, cat, sed, or diff to read or edit files. Run only the targeted test file/case for your change; never run `scripts/validate.sh` or full-repo lint/validation scripts.\n\n";

/// Claude `--allowedTools` rules mirroring the local checks table in Spec 55.
pub fn claude_allowed_tools() -> Vec<String> {
    let entries = [
        "Bash(pytest *)",
        "Bash(pytest)",
        "Bash(python -m pytest *)",
        "Bash(python -m unittest *)",
        "Bash(python3 -m pytest *)",
        "Bash(python3 -m unittest *)",
        "Bash(vitest *)",
        "Bash(jest *)",
        "Bash(tsc *)",
        "Bash(tsc)",
        "Bash(npm test*)",
        "Bash(npm run *)",
        "Bash(npx --no-install *)",
        "Bash(cargo test*)",
        "Bash(cargo check*)",
        "Bash(go test*)",
        "Read",
        "Edit",
        "Write",
        "Glob",
        "Grep",
    ];
    entries.into_iter().map(str::to_owned).collect()
}

/// Build the headless CLI argv for one benchmark attempt.
/// Never passes `--full-auto` to Codex (rejected by codex-cli 0.177.4+).
pub fn build_argv(
    harness: HarnessKind,
    model: &str,
    prompt: &str,
    cost_cap_microdollars: u64,
) -> Vec<String> {
    let full_prompt = if prompt.starts_with(PROMPT_PREFIX) {
        prompt.to_owned()
    } else {
        format!("{PROMPT_PREFIX}{prompt}")
    };
    match harness {
        HarnessKind::Claude => {
            let budget = format!("{:.2}", cost_cap_microdollars as f64 / 1_000_000.0);
            let mut argv = vec![
                "claude".to_owned(),
                "-p".to_owned(),
                "--no-session-persistence".to_owned(),
                "--permission-mode".to_owned(),
                "acceptEdits".to_owned(),
                "--strict-mcp-config".to_owned(),
                "--max-budget-usd".to_owned(),
                budget,
                "--model".to_owned(),
                model.to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--verbose".to_owned(),
            ];
            for rule in claude_allowed_tools() {
                argv.push("--allowedTools".to_owned());
                argv.push(rule);
            }
            argv.push(full_prompt);
            argv
        }
        HarnessKind::Codex => vec![
            "codex".to_owned(),
            "exec".to_owned(),
            "--ephemeral".to_owned(),
            "--sandbox".to_owned(),
            "workspace-write".to_owned(),
            "--json".to_owned(),
            "-m".to_owned(),
            model.to_owned(),
            full_prompt,
        ],
    }
}

/// Base environment allowlist for current-setup benchmark runs.
/// Never copies credentials; only passes through documented variable names if set.
pub fn current_setup_env(
    harness: HarnessKind,
    source_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut allowed = BTreeMap::new();
    let keys = [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TERM",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        harness.config_dir_env(),
        harness.api_key_env(),
    ];
    for key in keys {
        if let Some(value) = source_env.get(key)
            && !value.is_empty()
        {
            allowed.insert(key.to_owned(), value.clone());
        }
    }
    allowed
}

/// Return a read-only Cargo cache directory when available and credential-free.
/// Never returns a directory containing `credentials.toml`.
pub fn safe_cargo_cache_dir(cargo_home: &Path) -> Option<std::path::PathBuf> {
    if !cargo_home.is_dir() {
        return None;
    }
    if cargo_home.join("credentials.toml").exists() || cargo_home.join("credentials").exists() {
        return None;
    }
    let registry = cargo_home.join("registry");
    registry.is_dir().then_some(registry)
}

/// Overridable table of disallowed shell tokens/subcommands inside local checks.
const READ_ONLY_FILTERS: &[&str] = &[
    "head", "tail", "grep", "egrep", "fgrep", "rg", "wc", "sort", "uniq", "cat", "cut", "tr",
];

fn split_compound(command: &str) -> Option<Vec<(String, bool)>> {
    // Returns (segment, is_pipe_stage). Rejects unclosed quotes and subshells.
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = command.chars().peekable();
    let mut quote: Option<char> = None;
    let mut after_pipe = false;

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                current.push(ch);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else if ch == q {
                quote = None;
                current.push(ch);
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                current.push(ch);
            }
            '`' => return None,
            '$' if chars.peek() == Some(&'(') => return None,
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                let seg = current.trim().to_owned();
                if seg.is_empty() {
                    return None;
                }
                segments.push((seg, after_pipe));
                current.clear();
                after_pipe = false;
            }
            '|' if chars.peek() == Some(&'|') => {
                chars.next();
                let seg = current.trim().to_owned();
                if seg.is_empty() {
                    return None;
                }
                segments.push((seg, after_pipe));
                current.clear();
                after_pipe = false;
            }
            '|' => {
                let seg = current.trim().to_owned();
                if seg.is_empty() {
                    return None;
                }
                segments.push((seg, after_pipe));
                current.clear();
                after_pipe = true;
            }
            ';' => {
                let seg = current.trim().to_owned();
                if seg.is_empty() {
                    return None;
                }
                segments.push((seg, after_pipe));
                current.clear();
                after_pipe = false;
            }
            '\n' => return None,
            _ => current.push(ch),
        }
    }
    if quote.is_some() {
        return None;
    }
    let tail = current.trim().to_owned();
    if !tail.is_empty() {
        segments.push((tail, after_pipe));
    }
    (!segments.is_empty()).then_some(segments)
}

fn tokenize_simple(segment: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = segment.chars().peekable();
    let mut quote: Option<char> = None;

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            c if c.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
}

fn is_inside_checkout(target: &str, checkout: Option<&Path>) -> bool {
    if target.is_empty() || target.starts_with('~') {
        return false;
    }
    let path = Path::new(target);
    if path.is_relative() {
        let mut depth: isize = 0;
        for part in path.components() {
            match part {
                std::path::Component::Normal(_) => depth += 1,
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        return true;
    }
    checkout.is_some_and(|root| path.starts_with(root))
}

fn is_allowed_check_tokens(tokens: &[String]) -> bool {
    let mut i = 0;
    while i < tokens.len() && is_env_assignment(&tokens[i]) {
        i += 1;
    }
    let args = &tokens[i..];
    let Some(first) = args.first().map(String::as_str) else {
        return false;
    };
    if first.starts_with("node_modules/.bin/") || first.starts_with("./node_modules/.bin/") {
        let tool = first.rsplit('/').next().unwrap_or_default();
        return matches!(tool, "vitest" | "jest" | "tsc");
    }
    match first {
        "pytest" | "vitest" | "jest" | "tsc" => true,
        "python" | "python3" => {
            let mut j = 1;
            // Skip safe flags like `-B` or `-u`.
            while j < args.len() && matches!(args[j].as_str(), "-B" | "-u" | "-E" | "-s") {
                j += 1;
            }
            args.get(j).map(String::as_str) == Some("-m")
                && matches!(
                    args.get(j + 1).map(String::as_str),
                    Some("pytest" | "unittest")
                )
        }
        "npm" => match args.get(1).map(String::as_str) {
            Some("test") => true,
            Some("run") => args
                .get(2)
                .is_some_and(|script| !script.is_empty() && !script.starts_with('-')),
            _ => false,
        },
        "npx" => {
            args.get(1).map(String::as_str) == Some("--no-install")
                && matches!(
                    args.get(2).map(String::as_str),
                    Some("vitest" | "jest" | "tsc")
                )
        }
        "cargo" => matches!(args.get(1).map(String::as_str), Some("test" | "check")),
        "go" => args.get(1).map(String::as_str) == Some("test"),
        _ => false,
    }
}

/// Evaluate whether a shell command satisfies Spec 55's local-checks policy.
/// Rejects the entire command if any segment in a compound chain is disallowed.
pub fn is_local_check_allowed(command: &str, checkout: Option<&Path>) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains("validate.sh") {
        return false;
    }
    let Some(segments) = split_compound(trimmed) else {
        return false;
    };
    let mut saw_check = false;
    for (segment, is_pipe_stage) in segments {
        let tokens = tokenize_simple(&segment);
        if tokens.is_empty() {
            return false;
        }
        // Strip safe output redirection like `2>&1`.
        let filtered: Vec<String> = tokens
            .into_iter()
            .filter(|t| t != "2>&1" && t != "1>&2")
            .collect();
        if filtered.is_empty() {
            return false;
        }
        // Reject destructive/network redirections outside `2>&1`.
        if filtered
            .iter()
            .any(|t| t == ">" || t == ">>" || t == "<" || t == "<<" || t == "push")
        {
            return false;
        }
        if filtered[0] == "cd" {
            if is_pipe_stage || filtered.len() != 2 || !is_inside_checkout(&filtered[1], checkout) {
                return false;
            }
            continue;
        }
        if is_pipe_stage && READ_ONLY_FILTERS.contains(&filtered[0].as_str()) {
            continue;
        }
        if is_allowed_check_tokens(&filtered) {
            saw_check = true;
            continue;
        }
        return false;
    }
    saw_check
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedStream {
    pub observed_model: Option<String>,
    pub cost_microdollars: Option<u64>,
    pub cost_invalid: bool,
    pub tokens: Option<u64>,
    pub tool_calls: Option<u32>,
    pub retries: Option<u32>,
    pub first_useful_ms: Option<u32>,
    pub refused_commands: u32,
    pub quota_exhausted: bool,
    pub quota_reset_at: Option<String>,
    pub rate_limit_type: Option<String>,
    pub cost_cap_stopped: bool,
}

impl ParsedStream {
    /// Parse a single JSONL stream event from `claude` or `codex`.
    /// Unknown events are ignored. `rate_limit_event` is inspected structurally:
    /// only `rate_limit_info.status == "rejected"` triggers quota exhaustion.
    pub fn apply_event(&mut self, harness: HarnessKind, value: &Value) {
        let Some(obj) = value.as_object() else {
            return;
        };
        match harness {
            HarnessKind::Claude => self.apply_claude_event(obj),
            HarnessKind::Codex => self.apply_codex_event(obj),
        }
    }

    fn apply_claude_event(&mut self, obj: &serde_json::Map<String, Value>) {
        let ev_type = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        if ev_type == "rate_limit_event" {
            if let Some(info) = obj.get("rate_limit_info").and_then(Value::as_object) {
                let status = info.get("status").and_then(Value::as_str);
                if status == Some("rejected") {
                    self.quota_exhausted = true;
                    if let Some(reset) = info.get("resetsAt").and_then(Value::as_str) {
                        self.quota_reset_at = Some(reset.to_owned());
                    }
                    if let Some(kind) = info.get("rateLimitType").and_then(Value::as_str) {
                        self.rate_limit_type = Some(kind.to_owned());
                    }
                }
            }
            return;
        }
        if let Some(model) = obj.get("model").and_then(Value::as_str)
            && !model.is_empty()
            && self.observed_model.is_none()
        {
            self.observed_model = Some(model.to_owned());
        }
        if ev_type == "system"
            && let Some(model) = obj.get("model").and_then(Value::as_str)
            && !model.is_empty()
        {
            self.observed_model = Some(model.to_owned());
        }
        if ev_type == "assistant"
            && let Some(msg) = obj.get("message").and_then(Value::as_object)
        {
            if let Some(model) = msg.get("model").and_then(Value::as_str) {
                if model == "<synthetic>" {
                    if obj.get("error").is_some()
                        || msg
                            .get("content")
                            .and_then(Value::as_array)
                            .is_some_and(|arr| {
                                arr.iter().any(|item| {
                                    let text = item
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_ascii_lowercase();
                                    text.contains("rate limit")
                                        || text.contains("limit reached")
                                        || text.contains("5-hour")
                                        || text.contains("five-hour")
                                })
                            })
                    {
                        self.quota_exhausted = true;
                    }
                } else if !model.is_empty() {
                    self.observed_model = Some(model.to_owned());
                }
            }
            if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                let calls = blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                    .count() as u32;
                if calls > 0 {
                    self.tool_calls = Some(self.tool_calls.unwrap_or(0).saturating_add(calls));
                }
            }
            if let Some(usage) = msg.get("usage").and_then(Value::as_object) {
                let sum = [
                    "input_tokens",
                    "output_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .filter_map(|k| usage.get(*k).and_then(Value::as_u64))
                .sum::<u64>();
                if sum > 0 {
                    self.tokens = Some(self.tokens.unwrap_or(0).saturating_add(sum));
                }
            }
        }
        if ev_type == "user"
            && let Some(blocks) = obj
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
        {
            for block in blocks {
                if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                    self.retries = Some(self.retries.unwrap_or(0).saturating_add(1));
                }
            }
        }
        if ev_type == "result" {
            if let Some(denials) = obj.get("permission_denials").and_then(Value::as_array) {
                self.refused_commands = self.refused_commands.saturating_add(denials.len() as u32);
            }
            if let Some(subtype) = obj.get("subtype").and_then(Value::as_str)
                && matches!(subtype, "error_max_budget_usd" | "max_budget_exceeded")
            {
                self.cost_cap_stopped = true;
            }
            if let Some(reason) = obj.get("terminal_reason").and_then(Value::as_str)
                && matches!(reason, "budget_exceeded" | "error_max_budget_usd")
            {
                self.cost_cap_stopped = true;
            }
            if let Some(usd) = obj.get("total_cost_usd").and_then(Value::as_f64) {
                if usd.is_finite() && usd >= 0.0 {
                    self.cost_microdollars = Some((usd * 1e6).ceil() as u64);
                } else {
                    self.cost_invalid = true;
                }
            }
            if let Some(usage) = obj.get("usage").and_then(Value::as_object) {
                let total = [
                    "input_tokens",
                    "output_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .filter_map(|k| usage.get(*k).and_then(Value::as_u64))
                .sum::<u64>();
                if total > 0 {
                    self.tokens = Some(self.tokens.unwrap_or(0).max(total));
                }
            }
            if let Some(ms) = obj.get("first_useful_ms").and_then(Value::as_u64) {
                self.first_useful_ms = u32::try_from(ms).ok();
            }
            if let Some(usage_models) = obj.get("modelUsage").and_then(Value::as_object)
                && usage_models.len() == 1
                && let Some(model) = usage_models.keys().next()
            {
                self.observed_model = Some(model.clone());
            }
        }
    }

    fn apply_codex_event(&mut self, obj: &serde_json::Map<String, Value>) {
        let ev_type = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        if let Some(model) = obj.get("model").and_then(Value::as_str)
            && !model.is_empty()
        {
            self.observed_model = Some(model.to_owned());
        }
        if ev_type == "error"
            && let Some(msg) = obj.get("message").and_then(Value::as_str)
        {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("rate limit")
                || lower.contains("quota")
                || lower.contains("limit reached")
            {
                self.quota_exhausted = true;
            }
        }
        if ev_type == "item.completed"
            && let Some(kind) = obj
                .get("item")
                .and_then(|i| i.get("type"))
                .and_then(Value::as_str)
            && matches!(kind, "command_execution" | "file_change" | "tool_call")
        {
            self.tool_calls = Some(self.tool_calls.unwrap_or(0).saturating_add(1));
        }
        if ev_type == "turn.completed"
            && let Some(usage) = obj.get("usage").and_then(Value::as_object)
        {
            let sum = ["input_tokens", "output_tokens", "cached_input_tokens"]
                .iter()
                .filter_map(|k| usage.get(*k).and_then(Value::as_u64))
                .sum::<u64>();
            if sum > 0 {
                self.tokens = Some(self.tokens.unwrap_or(0).saturating_add(sum));
            }
        }
    }
}

/// Parse an entire JSONL stream from a harness into aggregated metrics.
pub fn parse_stream(harness: HarnessKind, stdout: &[u8]) -> ParsedStream {
    let mut parsed = ParsedStream::default();
    let text = String::from_utf8_lossy(stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            parsed.apply_event(harness, &value);
        }
    }
    parsed
}
