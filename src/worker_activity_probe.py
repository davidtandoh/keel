"""Shared transcript reader, embedded before workers_probe.py by workers.rs.

Process capture, file safety and harness discovery belong to workers_probe.py.
This module owns transcript correlation and event normalization for both callers.
"""
from __future__ import annotations

import heapq
import unicodedata
from typing import TYPE_CHECKING

# Rust concatenates both probe fragments before execution. Describe the
# second fragment's bindings to static tools without importing it at runtime.
if TYPE_CHECKING:
    import json
    import os
    import re
    import signal
    import stat
    import sys
    import time
    from pathlib import Path

    from workers_probe import (
        DEADLINE,
        HARD_DEADLINE,
        capture,
        expire_probe,
        git_branch,
        lifecycle_state,
        lifecycle_evidence,
        git_directory,
        process_directories,
        safe_label,
        sample_processes,
    )


# Directory entries, candidate files, bytes and event counts are independently
# bounded. A host with a large session history must still finish its process scan.
MAX_ENTRIES = 4096
MAX_FILES = 8
MAX_EVENTS = 40
MAX_DIFF_BYTES = 8192


def _redact_common(value):
    value = re.sub(r"-----BEGIN [^-\n]+-----.*?(?:-----END [^-\n]+-----|$)",
                   "[REDACTED]", value, flags=re.S)
    value = re.sub(r"(?i)(?:bearer|api-key|password=|token=)\s*[^\s]+", "[REDACTED]", value)
    markers = "|".join(re.escape(x) for x in sys.argv[1].split())
    return re.sub(r"(?i)(?:" + markers + r")[^\s]*", "[REDACTED]", value)


def scrub(value, limit):
    if not isinstance(value, str):
        return ""
    value = _redact_common(value)
    value = "".join(" " if c.isspace() else c for c in value
                    if c.isspace() or not unicodedata.category(c).startswith("C"))
    return _redact_common(value)[:limit]


def scrub_multiline(value, limit):
    if not isinstance(value, str):
        return ""
    value = _redact_common(value)
    cleaned = "".join(
        c if (c == "\n" or (c.isspace() and c != "\r") or not unicodedata.category(c).startswith("C"))
        else (" " if c == "\r" else "")
        for c in value
    )
    return _redact_common(cleaned)[:limit]


def _extract_user_text(raw):
    if isinstance(raw, list):
        parts = []
        for item in raw:
            if isinstance(item, dict) and item.get("type") in ("text", "input_text"):
                txt = item.get("text")
                if isinstance(txt, str) and txt.strip():
                    parts.append(txt.strip())
            elif isinstance(item, str) and item.strip():
                parts.append(item.strip())
        raw = "\n".join(parts)
    if not isinstance(raw, str):
        return ""
    text = raw.strip()
    if "<USER_REQUEST>" in text:
        after = text.split("<USER_REQUEST>", 1)[1]
        text = after.split("</USER_REQUEST>", 1)[0].strip()
    if not text or any(
        text.startswith(prefix)
        for prefix in ("<SYSTEM_MESSAGE>", "<CONTEXT_SUMMARY>", "<local-command-", "<command-name>")
    ):
        return ""
    return text


def keel_state_dirs(home):
    """Return the state directory, then the default when it was relocated.

    Mirror state_dir.rs on the probed host. Job and worker lease records stay
    in the default directory even when the environment relocates other state.
    """
    default = home / ".keel"
    for name in ("KEEL_STATE_DIR", "KEEL_HOME"):
        value = os.environ.get(name, "")
        if value:
            path = Path(value)
            if path.is_absolute() and ".." not in path.parts and path != default:
                return [path, default]
            break
    return [default]


def transcript_candidates(harness, cwd):
    home = Path.home()
    roots = []
    if harness == "codex":
        roots = [home / ".codex/sessions"]
    elif harness == "claude":
        try:
            with os.scandir(home) as entries:
                for index, entry in enumerate(entries):
                    if index >= MAX_ENTRIES or time.monotonic() >= DEADLINE:
                        break
                    if (entry.name == ".claude" or entry.name.startswith(".claude-")) and entry.is_dir(follow_symlinks=False):
                        roots.append(Path(entry.path) / "projects")
        except OSError:
            pass
    elif harness == "antigravity":
        roots = [home / ".gemini/antigravity-cli/brain"]
    elif harness == "keel-loop":
        roots = [state / "receipts" for state in keel_state_dirs(home)]
        if cwd is not None:
            roots.insert(0, cwd / ".keel/jobs")
    pending = [(root, 0) for root in roots[:32]]
    newest = []
    visited = 0
    while pending and visited < MAX_ENTRIES and time.monotonic() < DEADLINE:
        directory, depth = pending.pop()
        try:
            # Reject symlink ancestors as well as symlink leaves.
            if directory.resolve() != directory:
                continue
            with os.scandir(directory) as entries:
                for entry in entries:
                    visited += 1
                    if visited > MAX_ENTRIES or time.monotonic() >= DEADLINE:
                        break
                    if entry.is_dir(follow_symlinks=False) and depth < 8:
                        if len(pending) < 256:
                            pending.append((Path(entry.path), depth + 1))
                        continue
                    path = Path(entry.path)
                    eligible = path.suffix == ".jsonl"
                    if harness == "antigravity":
                        eligible = path.name == "transcript.jsonl" and path.parent.name == "logs" and path.parent.parent.name == ".system_generated"
                    elif harness == "keel-loop":
                        eligible = path.suffix in (".log", ".json")
                    if eligible and entry.is_file(follow_symlinks=False):
                        # Prefer project-scoped paths, then recency; never read more
                        # than eight files even if no candidate can be correlated.
                        match = int(cwd is not None and cwd.name in str(path))
                        heapq.heappush(newest, (match, entry.stat(follow_symlinks=False).st_mtime_ns, str(path)))
                        if len(newest) > MAX_FILES:
                            heapq.heappop(newest)
        except OSError:
            continue
    return [Path(item[2]) for item in sorted(newest, reverse=True)]


def transcript_tail(path, limit):
    if path.resolve() != path:
        return ""
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb", buffering=0) as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode):
            return ""
        offset = max(0, info.st_size - limit)
        source.seek(offset)
        data = source.read(limit)
    if offset:
        data = data.partition(b"\n")[2]  # Never expose a partial JSON/PEM record.
    text = data.decode("utf-8", "replace")
    if path.suffix == ".log":
        if offset and "-----END " in text and "-----BEGIN " not in text:
            text = text.split("-----END ", 1)[1].partition("-----")[2]
        text = re.sub(r"-----BEGIN [^-\n]+-----.*?(?:-----END [^-\n]+-----|$)", "[REDACTED]", text, flags=re.S)
    return text

def transcript_head(path, limit=4096):
    if path.resolve() != path:
        return ""
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb", buffering=0) as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode):
            return ""
        data = source.read(limit)
    return data.decode("utf-8", "replace")


def event_rows(text, plain_log=False):
    events = []
    try:
        document = json.loads(text)
        if isinstance(document, dict):
            text = json.dumps(document)
    except (ValueError, RecursionError):
        pass
    for line in text.splitlines():
        if time.monotonic() >= DEADLINE:
            break
        try:
            row = json.loads(line)
        except (ValueError, RecursionError):
            if plain_log and line.strip():
                events.append(dict(timestamp=None, kind="output", label="Output", preview=scrub(line, 220)))
                events = events[-MAX_EVENTS:]
            continue
        if not isinstance(row, dict):
            continue
        payload = row.get("payload", row.get("message", row))
        if not isinstance(payload, dict):
            payload = row
        timestamp = row.get("timestamp", row.get("ts", row.get("created_at")))
        if row.get("type") == "USER_INPUT":
            user_txt = _extract_user_text(row.get("content") or row.get("text") or row.get("prompt"))
            if user_txt:
                events.append(dict(timestamp=scrub(timestamp, 48) or None, kind="user",
                                   label="User", preview=scrub(user_txt, 600)))
                events = events[-MAX_EVENTS:]
            continue
        if row.get("type") == "PLANNER_RESPONSE":
            thinking = row.get("thinking")
            if isinstance(thinking, str) and thinking.strip():
                events.append(dict(timestamp=scrub(timestamp, 48) or None, kind="thought",
                                   label="Thinking", preview=scrub(thinking.strip(), 400)))
            tcalls = row.get("tool_calls")
            if isinstance(tcalls, list):
                for tc in tcalls[:16]:
                    if not isinstance(tc, dict):
                        continue
                    tname = tc.get("name") or tc.get("tool_name")
                    if not isinstance(tname, str):
                        continue
                    targs = tc.get("arguments", tc.get("args", {}))
                    if isinstance(targs, str):
                        try:
                            targs = json.loads(targs)
                        except (ValueError, RecursionError):
                            targs = {}
                    prev = ""
                    if isinstance(targs, dict):
                        prev = (targs.get("toolSummary") or targs.get("CommandLine")
                                or targs.get("Path") or targs.get("command")
                                or targs.get("path") or targs.get("query") or "")
                    events.append(dict(timestamp=scrub(timestamp, 48) or None, kind="tool",
                                       label=scrub(tname, 48), preview=scrub(str(prev) or tname, 220)))
            resp = row.get("response") or row.get("text")
            if isinstance(resp, str) and resp.strip():
                events.append(dict(timestamp=scrub(timestamp, 48) or None, kind="output",
                                   label="Assistant", preview=scrub(resp.strip(), 600)))
            events = events[-MAX_EVENTS:]
            continue
        content = payload.get("content")
        blocks = content if isinstance(content, list) else [payload]
        if payload.get("role") == "user" and not any(
            isinstance(b, dict) and b.get("type") == "tool_result" for b in blocks
        ):
            user_txt = _extract_user_text(content if content is not None else payload.get("text"))
            if user_txt:
                events.append(dict(timestamp=scrub(timestamp, 48) or None, kind="user",
                                   label="User", preview=scrub(user_txt, 600)))
                events = events[-MAX_EVENTS:]
            continue
        for block in blocks[:64]:
            if not isinstance(block, dict):
                continue
            kind = block.get("type", payload.get("type", row.get("type")))
            role = payload.get("role", payload.get("speaker", row.get("type")))
            if kind in (None, "assistant", "model") and role in ("assistant", "model"):
                kind = "text"
            if kind in (None, "user") and role == "user":
                user_txt = _extract_user_text(block.get("text") or block.get("content") or block.get("message"))
                if user_txt:
                    events.append(dict(timestamp=scrub(timestamp, 48) or None, kind="user",
                                       label="User", preview=scrub(user_txt, 600)))
                    events = events[-MAX_EVENTS:]
                continue
            if kind is None and isinstance(block.get("status"), str):
                kind = "status"
            tool = block.get("name", block.get("tool_name"))
            max_len = 220
            if kind in ("tool_use", "function_call", "tool_call") and isinstance(tool, str):
                event_kind, label = "tool", tool
                arguments = block.get("input", block.get("arguments", {}))
                if isinstance(arguments, str):
                    try:
                        arguments = json.loads(arguments)
                    except (ValueError, RecursionError):
                        arguments = {}
                detail = ""
                if isinstance(arguments, dict):
                    detail = (arguments.get("toolSummary") or arguments.get("command") or arguments.get("cmd")
                              or arguments.get("CommandLine") or arguments.get("file_path")
                              or arguments.get("Path") or arguments.get("path") or "")
                preview = detail if isinstance(detail, str) else ""
            elif kind in ("thinking", "reasoning", "thought", "agent_reasoning"):
                event_kind, label = "thought", "Thinking"
                summary = block.get("summary")
                if isinstance(summary, list):
                    summary = " ".join(s.get("text", "") for s in summary if isinstance(s, dict))
                preview = (
                    block.get("thinking")
                    or block.get("text")
                    or (summary if isinstance(summary, str) else "")
                    or "Thinking"
                )
                max_len = 400
            elif kind in ("error", "failed"):
                event_kind, label, preview = "error", "Error", block.get("message", block.get("text", "Error"))
            elif kind in ("status", "task_complete", "turn_aborted", "task_started"):
                event_kind, label, preview = "status", "Status", block.get("text", block.get("status", "Waiting for user" if kind == "task_complete" else kind))
            elif kind in ("function_call_output", "tool_result"):
                event_kind, label = "output", "Tool result"
                preview = block.get("text", block.get("output", block.get("content", block.get("message", "Tool result"))))
            elif kind in ("text", "output_text", "agent_message", "output", "message"):
                if payload.get("role") == "user":
                    continue
                event_kind, label = "output", "Assistant"
                preview = block.get("text", block.get("output", block.get("content", block.get("message", "Output"))))
                max_len = 600
            else:
                continue
            events.append(dict(timestamp=scrub(timestamp, 48) or None, kind=event_kind,
                               label=scrub(label, 48), preview=scrub(str(preview), max_len)))
            events = events[-MAX_EVENTS:]
    return events


def find_activity(harness, cwd, limit, budget):
    if budget[0] <= 0:
        return []
    for path in transcript_candidates(harness, cwd):
        if budget[0] <= 0 or time.monotonic() >= DEADLINE:
            break
        budget[0] -= 1
        try:
            text = transcript_tail(path, limit)
        except (OSError, RuntimeError):
            continue
        # Never attribute another project's newest session to this worker.
        # Cwd in JSON is preferred; encoded Claude project paths are also valid.
        if cwd is not None:
            encoded = str(cwd).replace(os.sep, "-")
            matches_path = cwd.name in path.parts or encoded in path.parts or path.parent == cwd / ".keel/jobs"
            matches_cwd = False
            head = ""
            try:
                head = transcript_head(path, 4096)
            except (OSError, RuntimeError):
                pass
            if str(cwd) in head or (len(cwd.name) >= 3 and f"/{cwd.name}" in head):
                matches_cwd = True
            if not matches_cwd:
                for line in (*head.splitlines(), text, *text.splitlines()):
                    try:
                        row = json.loads(line)
                    except (ValueError, RecursionError):
                        continue
                    if isinstance(row, dict):
                        payload = row.get("payload", {})
                        declared = row.get("cwd", row.get("worktree", payload.get("cwd") if isinstance(payload, dict) else None))
                        if isinstance(declared, str) and (declared == str(cwd) or Path(declared).name == cwd.name):
                            matches_cwd = True
                            break
            if not matches_path and not matches_cwd:
                continue
        events = event_rows(text, plain_log=path.suffix == ".log")
        if events:
            return events
    return []


def current_activity(events):
    tool = next((event["label"] for event in reversed(events) if event["kind"] == "tool"), None)
    if not events:
        return None, None
    event = events[-1]
    if event["kind"] == "tool":
        prefix = "Editing" if any(word in event["label"].lower() for word in ("edit", "write", "patch")) else "Running"
        action = prefix + " " + (event["preview"] or event["label"])
    else:
        action = {"thought": "Thinking", "output": "Producing output", "error": "Reporting error"}.get(event["kind"], event["preview"] or "Waiting for user")
    return scrub(action, 120), scrub(tool, 48) or None


def worktree_diff(cwd):
    if cwd is None or time.monotonic() >= DEADLINE:
        return None
    try:
        if git_directory(cwd) is None:
            return None
    except (OSError, RuntimeError, ValueError):
        return None
    raw = capture(
        [
            "git",
            "-C",
            str(cwd),
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "diff",
            "--no-color",
            "--patch",
            "--stat",
        ],
        MAX_DIFF_BYTES,
        0.4,
    )
    if not raw:
        return None
    cleaned = scrub_multiline(raw.decode("utf-8", "replace"), MAX_DIFF_BYTES).strip()
    return cleaned or None


def activity_main(pid):
    linux = sys.platform.startswith("linux")
    signal.signal(signal.SIGALRM, expire_probe)
    signal.setitimer(signal.ITIMER_REAL, max(0.001, HARD_DEADLINE - time.monotonic()))
    workers = sample_processes(linux, pid)
    worker = next((row for row in workers if row["pid"] == pid), None)
    if worker is None:
        raise SystemExit(1)
    cwd = dict(process_directories([worker], linux)).get(pid)
    events = find_activity(worker["harness"], cwd, 128 * 1024, [MAX_FILES])
    lifecycle_evidence(worker, events)
    source = "transcript" if events else "process"
    action, _ = current_activity(events)
    state = "working" if worker["recently_active"] or worker["cpu_percent"] > 0.5 else "idle"
    if not events:
        action = "Running" if state == "working" else "Waiting"
        events = [dict(timestamp=None, kind="status", label="Process state", preview=action)]
    diff_text = worktree_diff(cwd)
    complete = cwd is not None and time.monotonic() < DEADLINE
    result = dict(lifecycle=lifecycle_state(worker, complete), probe_complete=complete,
                  project=safe_label(cwd.name) if cwd else None, pid=pid, harness=worker["harness"], state=state, current_action=action,
                  worktree=safe_label(cwd.name) if cwd else None,
                  branch=git_branch(cwd) if cwd else None, events=events, source=source)
    if diff_text:
        result["diff"] = diff_text
    output = json.dumps(result, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    if len(output.encode()) > 48 * 1024 and "diff" in result:
        result.pop("diff", None)
        output = json.dumps(result, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    if len(output.encode()) > 48 * 1024:
        result["events"] = result["events"][-16:]
        output = json.dumps(result, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    if len(output.encode()) > 48 * 1024:
        raise SystemExit(1)
    print(output)
