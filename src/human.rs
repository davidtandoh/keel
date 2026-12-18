//! Terminal presentation only. Serialized reports keep the original fields.
use std::io::{self, IsTerminal};

fn style(text: &str, code: &str) -> String {
    if io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

pub fn heading(text: &str) -> String {
    style(text, "1")
}

pub fn badge(text: &str) -> String {
    let code = match text.trim() {
        "Pass" | "GREEN" => "1;32",
        "Warn" | "YELLOW" | "[warning]" => "1;33",
        "Fail" | "RED" | "[urgent]" => "1;31",
        _ => "1;36",
    };
    style(text, code)
}

pub fn hint(text: &str, indent: usize) -> String {
    // Drop only a trailing display flag. Quoted paths may contain "--json".
    let plain = text
        .strip_suffix(" --json")
        .map_or_else(|| text.replace(" --json`", "`"), str::to_owned);
    let safe = crate::terminal(&plain);
    // Keep a quoted next command together when it would cross a line.
    let lines = if safe.chars().count() + indent > 80
        && let Some((reason, command)) = safe.rsplit_once("`keel ")
    {
        format!(
            "{}\n{:indent$}{}",
            wrap(reason.trim_end(), indent),
            "",
            wrap(&format!("`keel {command}"), indent)
        )
    } else {
        wrap(&safe, indent)
    };
    style(&lines, "2")
}

/// Wrap plain text before styling, keeping every character in long labels.
pub fn wrap(text: &str, indent: usize) -> String {
    let width = 80_usize.saturating_sub(indent).max(1);
    let mut result = String::new();
    let mut rest = text;
    while let Some((end, _)) = rest.char_indices().nth(width) {
        let split = rest[..end].rfind(' ').filter(|&i| i > 0).unwrap_or(end);
        result.push_str(&rest[..split]);
        result.push('\n');
        result.push_str(&" ".repeat(indent));
        rest = rest[split..].strip_prefix(' ').unwrap_or(&rest[split..]);
    }
    result.push_str(rest);
    result
}
