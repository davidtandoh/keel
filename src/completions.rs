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

// Use a single public command tree for all three shells. A transition either
// selects the canonical child (including via an alias) or consumes a value.
#[derive(Default)]
struct CompletionTree {
    transitions: String,
    candidates: String,
}

impl CompletionTree {
    fn visit(&mut self, shell: ShellKind, node: &str, command: &Command) {
        let mut choices = vec!["--help".to_owned(), "-h".to_owned()];
        if command.get_version().is_some() {
            choices.extend(["--version".into(), "-V".into()]);
        }
        for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
            let longs = arg
                .get_long()
                .into_iter()
                .chain(arg.get_visible_aliases().into_iter().flatten());
            let shorts = arg
                .get_short()
                .into_iter()
                .chain(arg.get_visible_short_aliases().into_iter().flatten());
            for flag in longs
                .map(|name| format!("--{name}"))
                .chain(shorts.map(|name| format!("-{name}")))
            {
                if arg.get_action().takes_values() {
                    self.transition(shell, node, &flag, None);
                }
                choices.push(flag);
            }
        }
        for child in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            let next = format!("{node}/{}", child.get_name());
            for name in std::iter::once(child.get_name()).chain(child.get_visible_aliases()) {
                self.transition(shell, node, name, Some(&next));
                choices.push(name.to_owned());
            }
            self.visit(shell, &next, child);
        }
        choices.sort_unstable();
        choices.dedup();
        let words = choices.join(" ");
        match shell {
            ShellKind::Fish => {
                let _ = writeln!(
                    self.candidates,
                    "    case '{node}'\n      printf '%s\\n' {words}"
                );
            }
            _ => {
                let _ = writeln!(self.candidates, "    '{node}') choices='{words}' ;;");
            }
        }
    }

    fn transition(&mut self, shell: ShellKind, node: &str, word: &str, next: Option<&str>) {
        let (var, value) = next.map_or(("skip", "1"), |child| ("node", child));
        match shell {
            ShellKind::Fish => {
                let _ = writeln!(
                    self.transitions,
                    "      case '{node}:{word}'\n        set {var} '{value}'"
                );
            }
            _ => {
                let _ = writeln!(
                    self.transitions,
                    "      '{node}:{word}') {var}='{value}' ;;"
                );
            }
        }
    }
}

pub fn render_completions(shell: ShellKind) -> String {
    let mut tree = CompletionTree::default();
    tree.visit(shell, "keel", &crate::Cli::command());
    let CompletionTree {
        transitions,
        candidates,
    } = tree;
    if matches!(shell, ShellKind::Fish) {
        return format!(
            r#"function __keel_complete
  set -l node keel
  set -l skip 0
  set -l tokens (commandline -opc)
  for token in $tokens[2..-1]
    if test "$token" = --
      return
    end
    if test $skip = 1
      set skip 0
      continue
    end
    switch "$node:$token"
{transitions}    end
  end
  test $skip = 0; or return
  switch "$node"
{candidates}  end
end
complete -c keel -f -a '(__keel_complete)'
"#
        );
    }

    let (start, finish) = if matches!(shell, ShellKind::Bash) {
        (
            r#"_keel_complete() {
  COMPREPLY=()
  local i node=keel skip=0 token choices
  for ((i=1; i<COMP_CWORD; i++)); do
    token="${COMP_WORDS[i]}"
"#,
            r#"  while IFS= read -r token; do COMPREPLY+=("$token"); done < <(compgen -W "$choices" -- "${COMP_WORDS[COMP_CWORD]}")
}
complete -F _keel_complete keel
"#,
        )
    } else {
        (
            r#"#compdef keel
_keel() {
  local i node=keel skip=0 token choices
  for ((i=2; i<CURRENT; i++)); do
    token="$words[i]"
"#,
            r#"  compadd -- ${=choices}
}
if [[ $ZSH_EVAL_CONTEXT == *:file ]]; then
  compdef _keel keel
else
  _keel "$@"
fi
"#,
        )
    };
    format!(
        r#"{start}    [[ "$token" == -- ]] && return 0
    if (( skip )); then skip=0; continue; fi
    case "$node:$token" in
{transitions}    esac
  done
  (( skip )) && return 0
  case "$node" in
{candidates}  esac
{finish}"#
    )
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
