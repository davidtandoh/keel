//! Deterministic shell scripts derived from the CLI's Clap command tree.
use std::fmt::Write;

use clap::{Command, CommandFactory, ValueEnum};
use serde::Serialize;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
}

fn choices(command: &Command) -> Vec<String> {
    let mut words = vec!["--help".to_owned(), "-h".to_owned()];
    for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
        words.extend(arg.get_long().map(|long| format!("--{long}")));
        words.extend(arg.get_short().map(|short| format!("-{short}")));
    }
    words.extend(
        command
            .get_subcommands()
            .filter(|sub| !sub.is_hide_set())
            .map(|sub| sub.get_name().to_owned()),
    );
    words.sort_unstable();
    words.dedup();
    words
}

pub fn render_completions(shell: ShellKind) -> String {
    let command = crate::Cli::command();
    let top = choices(&command).join(" ");
    let mut script = String::new();
    match shell {
        ShellKind::Bash => {
            let _ = writeln!(
                script,
                "_keel_complete() {{\n  local word choices='{top}'\n  if (( COMP_CWORD > 1 )); then\n    case \"${{COMP_WORDS[1]}}\" in"
            );
        }
        ShellKind::Zsh => {
            let _ = writeln!(
                script,
                "#compdef keel\n_keel() {{\n  local choices='{top}'\n  if (( CURRENT > 2 )); then\n    case \"$words[2]\" in"
            );
        }
        ShellKind::Fish => {
            fish_choices(&mut script, "__fish_use_subcommand", choices(&command));
        }
    }
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        let name = sub.get_name();
        let options = choices(sub).join(" ");
        match shell {
            ShellKind::Bash | ShellKind::Zsh => {
                let _ = writeln!(script, "      {name}) choices='{options}' ;;");
            }
            ShellKind::Fish => {
                let condition = format!("__fish_seen_subcommand_from {name}");
                fish_choices(&mut script, &condition, choices(sub));
            }
        }
    }
    match shell {
        ShellKind::Bash => script.push_str(
            "    esac\n  fi\n  COMPREPLY=()\n  while IFS= read -r word; do COMPREPLY+=(\"$word\"); done < <(compgen -W \"$choices\" -- \"${COMP_WORDS[COMP_CWORD]}\")\n}\ncomplete -F _keel_complete keel\n",
        ),
        ShellKind::Zsh => script.push_str(
            "    esac\n  fi\n  compadd -- ${=choices}\n}\nif [[ $zsh_eval_context == *:file ]]; then\n  compdef _keel keel\nelse\n  _keel \"$@\"\nfi\n",
        ),
        ShellKind::Fish => {}
    }
    script
}

fn fish_choices(script: &mut String, condition: &str, choices: Vec<String>) {
    for word in choices {
        let (kind, value) = if let Some(flag) = word.strip_prefix("--") {
            ("-l", flag)
        } else if let Some(flag) = word.strip_prefix('-') {
            ("-s", flag)
        } else {
            ("-a", word.as_str())
        };
        let _ = writeln!(script, "complete -c keel -n '{condition}' {kind} {value}");
    }
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "Doctor wiring is owned by the follow-up CLI slice"
    )
)]
pub const HOST_TOOLS: [&str; 8] = [
    "herdr", "just", "bat", "eza", "tv", "glow", "spf", "posting",
];

#[derive(Debug, Serialize)]
pub struct HostTools<'a> {
    pub present: Vec<&'a str>,
    pub missing: Vec<&'a str>,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "Doctor wiring is owned by the follow-up CLI slice"
    )
)]
pub fn check_host_tools<'a>(
    required_tools: &[&'a str],
    mut available_lookup: impl FnMut(&str) -> bool,
) -> HostTools<'a> {
    let (present, missing) = required_tools
        .iter()
        .copied()
        .partition(|tool| available_lookup(tool));
    HostTools { present, missing }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_missing_and_present_tools_in_policy_order() {
        let report = check_host_tools(&HOST_TOOLS, |tool| matches!(tool, "herdr" | "tv"));
        assert_eq!(report.present, ["herdr", "tv"]);
        assert_eq!(
            report.missing,
            ["just", "bat", "eza", "glow", "spf", "posting"]
        );
    }
}
