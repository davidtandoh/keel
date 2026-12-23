//! The supported coding-agent harnesses and the processes that identify them.
//!
//! Worker counting, reconcile and doctor all read this table. The standalone
//! `workers_probe.py` carries its own copy because it is sent to hosts as one
//! script. The parity test below fails when the two disagree.

/// Arguments that turn a harness executable into a background helper.
pub struct DaemonRule {
    pub subcommands: &'static [&'static str],
    /// Flags that consume the next argument, so it is not the subcommand.
    pub value_flags: &'static [&'static str],
}

pub struct Harness {
    /// Matches the serialized `workers::Harness` name.
    pub id: &'static str,
    pub label: &'static str,
    /// Exact process basenames, including aliases.
    pub processes: &'static [&'static str],
    /// Executable to look for on `PATH`.
    pub cli: &'static str,
    pub daemon: Option<DaemonRule>,
}

pub const HARNESSES: &[Harness] = &[
    Harness {
        id: "claude",
        label: "Claude Code",
        processes: &["claude"],
        cli: "claude",
        daemon: None,
    },
    Harness {
        id: "codex",
        label: "Codex",
        processes: &["codex"],
        cli: "codex",
        daemon: Some(DaemonRule {
            subcommands: &[
                "app-server",
                "exec-server",
                "mcp-server",
                "mcp",
                "login",
                "logout",
                "completion",
            ],
            value_flags: &[
                "-c",
                "--config",
                "-p",
                "--profile",
                "-m",
                "--model",
                "-C",
                "--cd",
                "-s",
                "--sandbox",
                "-a",
                "--ask-for-approval",
                "--add-dir",
                "--local-provider",
                "-i",
                "--image",
                "--enable",
                "--disable",
            ],
        }),
    },
    Harness {
        id: "antigravity",
        label: "Antigravity",
        processes: &["agy", "antigravity"],
        cli: "agy",
        daemon: None,
    },
    Harness {
        id: "kiro",
        label: "Kiro",
        processes: &["kiro-cli", "kiro-cli-chat"],
        cli: "kiro-cli",
        daemon: None,
    },
];

/// Processes that the worker roster shows but admission does not count,
/// as `(process, roster id)`. The standalone probe can also list processes with
/// the roster id `other`, which are not supported harnesses.
pub const ROSTER_ONLY: &[(&str, &str)] = &[("keel-loop", "keel-loop")];

/// Find the harness for a `ps` command name, which can be a full path.
pub fn for_process(comm: &str) -> Option<&'static Harness> {
    let name = comm.rsplit('/').next()?;
    HARNESSES
        .iter()
        .find(|harness| harness.processes.contains(&name))
}

pub fn process_names() -> impl Iterator<Item = &'static str> {
    HARNESSES
        .iter()
        .flat_map(|harness| harness.processes.iter().copied())
}

pub fn cli_names() -> impl Iterator<Item = &'static str> {
    HARNESSES.iter().map(|harness| harness.cli)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::process::Command;

    #[test]
    fn harness_registry_resolves_exact_names_and_aliases() {
        for (comm, id) in [
            ("claude", Some("claude")),
            ("/usr/bin/codex", Some("codex")),
            ("agy", Some("antigravity")),
            ("/usr/local/bin/agy", Some("antigravity")),
            ("antigravity", Some("antigravity")),
            ("kiro-cli", Some("kiro")),
            ("/opt/kiro/kiro-cli-chat", Some("kiro")),
            ("claude-helper", None),
            ("my-codex", None),
            ("/opt/claude/node", None),
            ("omnigent", None),
            ("keel-loop", None),
            ("coordinator", None),
            ("sh", None),
            ("", None),
        ] {
            assert_eq!(for_process(comm).map(|harness| harness.id), id, "{comm}");
        }
        assert_eq!(
            cli_names().collect::<Vec<_>>(),
            ["claude", "codex", "agy", "kiro-cli"]
        );
    }

    #[test]
    fn harness_registry_names_are_unique_roster_ids_and_shell_safe() {
        let names: Vec<_> = process_names()
            .chain(ROSTER_ONLY.iter().map(|(name, _)| *name))
            .collect();
        assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
        for (id, name) in HARNESSES
            .iter()
            .flat_map(|harness| harness.processes.iter().map(|name| (harness.id, *name)))
            .chain(ROSTER_ONLY.iter().map(|&(name, id)| (id, name)))
        {
            let parsed: crate::workers::Harness =
                serde_json::from_value(id.into()).expect("registry id is a roster harness");
            assert_eq!(serde_json::to_value(parsed).unwrap(), id);
            // The probe also inserts these into single-quoted shell words.
            assert!(is_shell_safe(name), "{name}");
            assert!(name.len() <= 15 || names.contains(&&name[..15]), "{name}");
        }
        for harness in HARNESSES {
            assert!(harness.processes.contains(&harness.cli), "{}", harness.id);
            if let Some(rule) = &harness.daemon {
                for word in rule.subcommands.iter().chain(rule.value_flags) {
                    assert!(is_shell_safe(word), "{word}");
                }
            }
        }
    }

    fn is_shell_safe(word: &str) -> bool {
        !word.is_empty()
            && word
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    }

    #[test]
    fn harness_registry_matches_the_standalone_worker_probe() {
        // Evaluate only the literal tables. Importing the probe reads argv and
        // starts its deadline.
        let read_tables = r#"
import ast, json, sys
wanted = {"HARNESS", "CODEX_DAEMON_SUBCOMMANDS", "CODEX_VALUE_FLAGS"}
found = {}
for node in ast.parse(sys.argv[1]).body:
    if isinstance(node, ast.Assign) and node.targets[0].id in wanted:
        value = ast.literal_eval(node.value)
        found[node.targets[0].id] = sorted(value) if isinstance(value, set) else value
print(json.dumps(found))
"#;
        let output = Command::new("python3")
            .args(["-I", "-c", read_tables, include_str!("workers_probe.py")])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let python: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let processes: BTreeMap<_, _> = HARNESSES
            .iter()
            .flat_map(|harness| harness.processes.iter().map(|name| (*name, harness.id)))
            .chain(ROSTER_ONLY.iter().copied())
            .collect();
        let mut roster: BTreeMap<String, String> =
            serde_json::from_value(python["HARNESS"].clone()).unwrap();
        for name in roster.keys().filter(|name| name.len() > 15) {
            // Linux truncates process names to 15 bytes.
            assert_eq!(roster.get(&name[..15]), roster.get(name), "{name}");
        }
        // Processes listed as `other` must never count as harness workers.
        roster.retain(|name, id| {
            let other = id == "other";
            assert!(!other || for_process(name).is_none(), "{name}");
            !other
        });
        assert_eq!(serde_json::json!(roster), serde_json::json!(processes));

        // The Python probe has a daemon table only for Codex.
        let daemons: Vec<_> = HARNESSES
            .iter()
            .filter_map(|harness| Some((harness.id, harness.daemon.as_ref()?)))
            .collect();
        let [("codex", rule)] = daemons.as_slice() else {
            panic!("add the new daemon rule to workers_probe.py and this test");
        };
        for (table, words) in [
            ("CODEX_DAEMON_SUBCOMMANDS", rule.subcommands),
            ("CODEX_VALUE_FLAGS", rule.value_flags),
        ] {
            let words: BTreeSet<_> = words.iter().collect();
            assert_eq!(python[table], serde_json::json!(words), "{table}");
        }
    }
}
