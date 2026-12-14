use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, ensure};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::input::{MESSAGE_BYTES, open_regular, read_bounded};
use crate::local_file::secret_field;

pub const FIXTURE_BYTES: usize = 4 * 1024 * 1024;
const RING_ENTRIES: usize = 200;
const REDACTED: &str = "[redacted]";
const REDACTED_KEY: &str = "BEGIN PRIVATE KEY [redacted]";

#[derive(Args)]
pub struct Options {
    event: Event,
    #[arg(long)]
    ring_buffer: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Event {
    PreTool,
    PostTool,
    Stop,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Allow,
    Block,
}

#[derive(Serialize)]
pub struct Decision {
    pub decision: Verdict,
    pub reason: &'static str,
}

impl Decision {
    fn block(reason: &'static str) -> Self {
        Self {
            decision: Verdict::Block,
            reason,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedEvent {
    pub event: Event,
    pub payload: Value,
    #[serde(default)]
    pub prior_decision: Option<Verdict>,
}

pub fn evaluate(event: Event, payload: &Value) -> Decision {
    let reason = match (event, payload.as_object()) {
        (_, None) => Some("hook payload must be a JSON object"),
        (Event::PreTool, Some(_)) => pre_tool(payload),
        _ => None,
    };
    reason.map_or(
        Decision {
            decision: Verdict::Allow,
            reason: "policy allows this event",
        },
        Decision::block,
    )
}

fn pre_tool(payload: &Value) -> Option<&'static str> {
    let mut shell = false;
    let mut tool_present = false;
    for field in ["tool_name", "tool"] {
        if let Some(tool) = payload.get(field) {
            let Some(name) = tool.as_str().filter(|tool| !tool.trim().is_empty()) else {
                return Some("invalid tool name");
            };
            tool_present = true;
            let name = name.rsplit(['.', '/']).next().unwrap_or(name);
            shell |= matches!(
                name.to_ascii_lowercase().as_str(),
                "bash"
                    | "shell"
                    | "terminal"
                    | "exec"
                    | "command"
                    | "exec_command"
                    | "shell_command"
                    | "run_command"
                    | "run_shell_command"
                    | "local_shell"
            );
        }
    }
    let mut command_present = false;
    for input in [
        Some(payload),
        payload.get("tool_input"),
        payload.get("input"),
        payload.get("arguments"),
    ]
    .into_iter()
    .flatten()
    {
        for field in ["command", "cmd"] {
            if let Some(command) = input.get(field) {
                command_present = true;
                if let Some(reason) = command_reason(command) {
                    return Some(reason);
                }
            }
        }
    }
    if shell && !command_present {
        return Some("shell tool requires a command");
    }
    if !tool_present && !command_present {
        return Some("pre-tool payload requires a tool name or command");
    }
    None
}

fn command_reason(command: &Value) -> Option<&'static str> {
    if let Some(text) = command.as_str().filter(|text| !text.trim().is_empty()) {
        return shell_policy(text);
    }
    if let Some(argv) = command.as_array()
        && !argv.is_empty()
        && argv.iter().all(Value::is_string)
    {
        let text = argv
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        if !text.trim().is_empty() {
            return shell_policy(&text);
        }
    }
    Some("shell command must be a nonempty string or argument array")
}

fn shell_policy(text: &str) -> Option<&'static str> {
    if has_private_key_marker(text) {
        return Some("shell command contains private key material");
    }
    // Match common shell spellings without expanding variables or executing the command.
    for statement in text.split([';', '|', '&', '\n', '\r', '(', ')', '`']) {
        let words = statement
            .split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"'))
            .filter(|word| !word.is_empty());
        let mut last_word = None;
        let mut git_action = None;
        let mut git_action_after_next = None;
        let mut force_push = false;
        let mut hard_reset = false;
        let mut recursive = false;
        let mut forced = false;
        let mut root = false;
        let mut private_key = false;
        // Walk backwards so each executable sees the flags and operands to its right.
        for word in words.rev() {
            match basename(word) {
                "sudo" if last_word.is_some() => return Some("sudo requires manual approval"),
                "git" => {
                    if let Some(reason) = git_action {
                        return Some(reason);
                    }
                }
                "rm" if recursive && forced && root => {
                    return Some("recursive forced removal of a root directory is blocked");
                }
                "cat" | "head" | "tail" | "less" | "more" | "echo" | "printf" if private_key => {
                    return Some("printing private keys is blocked");
                }
                "tee" | "cp" | "mv" | "touch" if last_word.is_some_and(env_file) => {
                    return Some("writing to an environment secret file is blocked");
                }
                _ => (),
            }
            let next_action = match word {
                "push" => force_push.then_some("force push is blocked"),
                "reset" => hard_reset.then_some("hard reset is blocked"),
                "-C" | "-c" | "--git-dir" | "--work-tree" => git_action_after_next,
                arg if arg.starts_with('-') => git_action,
                _ => None,
            };
            git_action_after_next = git_action;
            git_action = next_action;
            last_word.get_or_insert(word);
            force_push |= matches!(
                word,
                "--force" | "--force-with-lease" | "--force-if-includes"
            ) || word.starts_with("--force-with-lease=")
                || word.starts_with('+')
                || short_flag(word, 'f');
            hard_reset |= word == "--hard";
            recursive |= word == "--recursive" || short_flag(word, 'r') || short_flag(word, 'R');
            forced |= word == "--force" || short_flag(word, 'f');
            root |= root_target(word);
            private_key |= private_key_reference(word);
        }
        if statement.split('>').skip(1).any(|target| {
            target
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '\'' | '"'))
                .split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '<'))
                .next()
                .is_some_and(env_file)
        }) {
            return Some("redirecting output to an environment secret file is blocked");
        }
    }
    None
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn short_flag(arg: &str, flag: char) -> bool {
    arg.strip_prefix('-')
        .is_some_and(|flags| !flags.starts_with('-') && flags.contains(flag))
}

fn root_target(arg: &str) -> bool {
    matches!(
        arg.trim_end_matches('/'),
        "" | "~" | "$HOME" | "${HOME}" | "/*" | "~/*" | "$HOME/*" | "${HOME}/*"
    )
}

fn env_file(arg: &str) -> bool {
    basename(arg) == ".env"
}

fn private_key_reference(arg: &str) -> bool {
    matches!(
        basename(arg),
        "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
    ) || arg.contains("$PRIVATE_KEY")
        || arg.contains("${PRIVATE_KEY}")
}

fn has_private_key_marker(text: &str) -> bool {
    text.match_indices("BEGIN ").any(|(start, _)| {
        let header = &text[start + "BEGIN ".len()..];
        [
            "PRIVATE KEY",
            "RSA PRIVATE KEY",
            "EC PRIVATE KEY",
            "DSA PRIVATE KEY",
            "OPENSSH PRIVATE KEY",
            "ENCRYPTED PRIVATE KEY",
        ]
        .iter()
        .any(|marker| header.starts_with(marker))
    })
}

fn redact(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Some(clean) = redact_text(text) {
                *text = clean;
            }
        }
        Value::Array(items) => {
            if items
                .iter()
                .filter_map(Value::as_str)
                .any(has_private_key_marker)
            {
                *items = vec![Value::from(REDACTED_KEY)];
            } else {
                items.iter_mut().for_each(redact);
            }
        }

        Value::Object(fields) => {
            *fields = std::mem::take(fields)
                .into_iter()
                .map(|(key, mut value)| {
                    if secret_field(&key) {
                        value = Value::from(REDACTED);
                    } else {
                        redact(&mut value);
                    }
                    (redact_text(&key).unwrap_or(key), value)
                })
                .collect();
        }
        _ => (),
    }
}

fn redact_text(text: &str) -> Option<String> {
    if has_private_key_marker(text) {
        // Retain the policy signal for replay and discard the entire key body.
        return Some(REDACTED_KEY.to_owned());
    }
    let mut clean = String::new();
    let mut copied = 0;
    for (start, _) in text.char_indices() {
        if start < copied {
            continue;
        }
        let suffix = &text[start..];
        if let Some(prefix) = ["sk-", concat!("gh", "p_"), concat!("AK", "IA"), "Bearer "]
            .into_iter()
            .find(|prefix| suffix.starts_with(prefix))
        {
            let tail = &suffix[prefix.len()..];
            let body = if prefix == "Bearer " {
                tail.trim_start_matches([' ', '\t'])
            } else {
                tail
            };
            let end = body
                .find(|c: char| !(c.is_ascii_alphanumeric() || "-_./+=~".contains(c)))
                .unwrap_or(body.len());
            clean.push_str(&text[copied..start]);
            clean.push_str(REDACTED);
            copied = start + suffix.len() - body.len() + end;
        }
    }
    if copied == 0 {
        return None;
    }
    clean.push_str(&text[copied..]);
    Some(clean)
}

fn append(path: &std::path::Path, mut record: RecordedEvent) -> Result<()> {
    redact(&mut record.payload);
    let line = serde_json::to_vec(&record)?;
    ensure!(
        line.len() < FIXTURE_BYTES,
        "hook record exceeds the ring byte limit"
    );

    let mut file = open_regular(
        path,
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600),
        true,
    )?;
    file.lock()?;
    let previous = read_bounded(&file, FIXTURE_BYTES)?;
    ensure!(previous.len() <= FIXTURE_BYTES, "hook ring exceeds 4 MiB");

    let mut entries = VecDeque::new();
    let mut length = line.len() + 1;
    for entry in previous
        .split(|byte| *byte == b'\n')
        .filter(|entry| !entry.is_empty())
    {
        ensure!(
            serde_json::from_slice::<RecordedEvent>(entry).is_ok(),
            "hook ring contains an invalid record"
        );
        length += entry.len() + 1;
        entries.push_back(entry);
        while entries.len() >= RING_ENTRIES || length > FIXTURE_BYTES {
            if let Some(expired) = entries.pop_front() {
                length -= expired.len() + 1;
            }
        }
    }

    let mut updated = Vec::with_capacity(length);
    for entry in entries.into_iter().chain(std::iter::once(line.as_slice())) {
        updated.extend_from_slice(entry);
        updated.push(b'\n');
    }
    file.rewind()?;
    file.write_all(&updated)?;
    file.set_len(updated.len() as u64)?;
    Ok(())
}

pub fn run(options: Options, input: impl Read, out: &mut impl Write) -> Result<ExitCode> {
    let decision = match read_bounded(input, MESSAGE_BYTES) {
        Err(_) => Decision::block("could not read hook payload"),
        Ok(bytes) if bytes.len() > MESSAGE_BYTES => Decision::block("hook payload exceeds 256 KiB"),
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(payload) => {
                let decision = evaluate(options.event, &payload);
                if let Some(path) = options.ring_buffer
                    && append(
                        &path,
                        RecordedEvent {
                            event: options.event,
                            payload,
                            prior_decision: Some(decision.decision),
                        },
                    )
                    .is_err()
                    && decision.decision == Verdict::Allow
                {
                    return write_decision(out, Decision::block("could not record hook event"));
                }
                decision
            }
            Err(_) => Decision::block("malformed hook JSON"),
        },
    };
    write_decision(out, decision)
}

fn write_decision(out: &mut impl Write, decision: Decision) -> Result<ExitCode> {
    serde_json::to_writer(&mut *out, &decision)?;
    writeln!(out)?;
    Ok(if decision.decision == Verdict::Block {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}
