"""Declarative terminal-session adapters shared by the worker and terminal probes.

Rust embeds this fragment ahead of each probe, so both use one classifier.
"""

import re
import shlex
from pathlib import Path

# Order is precedence. `env` keys are checked first, in session ID order.
# `executables` are exact names, never substrings. Set `env_is_id` to False
# when a variable proves the session but its value is not a shareable ID.
SESSION_ADAPTERS = (
    {"kind": "omnigent", "env": ("OMNIGENT_SESSION",), "executables": ("omnigent",), "env_is_id": True},
    {"kind": "rex", "env": ("REX_SESSION", "REX_BLOCK"), "executables": ("rex", "rex-login"), "env_is_id": True},
    {"kind": "herdr", "env": ("HERDR_WORKSPACE",), "executables": ("herdr",), "env_is_id": True},
    {"kind": "tmux", "env": ("TMUX",), "executables": ("tmux",), "env_is_id": False},
)
# A session manager without a descriptor can declare itself with these keys.
DECLARED_KIND, DECLARED_ID = "KEEL_SESSION_KIND", "KEEL_SESSION_ID"
SESSION_ENV_KEYS = (DECLARED_KIND, DECLARED_ID) + tuple(
    key for adapter in SESSION_ADAPTERS for key in adapter["env"]
)
SESSION_EXECUTABLES = frozenset(name for adapter in SESSION_ADAPTERS for name in adapter["executables"])
SESSION_KIND = re.compile(r"[a-z][a-z0-9-]{0,31}")
# These programs run another program named by a later argument.
LAUNCHERS = {
    "ash", "bash", "bun", "bunx", "dash", "deno", "env", "fish", "ksh", "node", "npx",
    "pnpm", "python", "sh", "sudo", "uv", "uvx", "zsh",
}
LAUNCHER_VERBS = {"dlx", "exec", "run", "tool"}


def split_command(text):
    try:
        return shlex.split(text)
    except ValueError:
        return text.split()


def executable_names(comm, words):
    """Return exact program names for a process, following known launchers only."""
    names = {Path(comm).name.lstrip("-")}
    module = False
    for index, word in enumerate(words[:8]):
        if index and word in ("-c", "-e", "--eval"):
            break  # The next argument is source text, not a program.
        if index and (word.startswith("-") or word in LAUNCHER_VERBS or re.match(r"[A-Za-z_]\w*=", word)):
            module = word == "-m"
            continue
        name = word.split(".", 1)[0] if module else Path(word).name.lstrip("-")
        name = re.sub(r"\.(?:c?js|mjs|py|ts)$", "", name)
        names.add(name)
        module = False
        if re.sub(r"[\d.]+$", "", name) not in LAUNCHERS:
            break
    return names


def classify_session(env, chain, safe_id):
    """Return (kind, session ID) from allowlisted environment and ancestry."""
    declared = env.get(DECLARED_KIND, "")
    if SESSION_KIND.fullmatch(declared):
        return declared, safe_id(env.get(DECLARED_ID, ""))
    running = set()
    for _, comm, words in chain:
        running |= executable_names(comm, words)
    for adapter in SESSION_ADAPTERS:
        present = [key for key in adapter["env"] if key in env]
        if present:
            ids = (safe_id(env[key]) for key in present) if adapter["env_is_id"] else ()
            return adapter["kind"], next((value for value in ids if value), None)
        if running.intersection(adapter["executables"]):
            return adapter["kind"], None
    return "cli", None
