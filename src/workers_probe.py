"""Emit worker metadata from a single Linux or macOS host."""

import json
import math
import os
import re
import selectors
import shlex
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import TYPE_CHECKING

CODEX_DAEMON_SUBCOMMANDS = {
    "app-server",
    "exec-server",
    "mcp-server",
    "mcp",
    "login",
    "logout",
    "completion",
}
CODEX_VALUE_FLAGS = {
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
}

# workers.rs embeds these definitions ahead of this fragment.
if TYPE_CHECKING:
    from worker_activity_probe import activity_main, current_activity, find_activity


SECRET_MARKER = re.compile(r"(?:^|[^a-z0-9])(?:" + "|".join(map(re.escape, sys.argv[1].split())) + ")")
MAX_WORKERS = 32
MAX_PS_BYTES = 1024 * 1024
MAX_PATH_BYTES = 4096
ELAPSED = re.compile(r"(?:[0-9]{1,11}-)?(?:[0-9]{2}:)?[0-9]{2}:[0-9]{2}")
# Leave 250 ms for serialization inside the three-second host budget; the
# caller's four-second deadline also covers interpreter startup and SSH.
DEADLINE = time.monotonic() + 2.75
HARD_DEADLINE = DEADLINE + 0.25
HARNESS = {
    "codex": "codex",
    "claude": "claude",
    "agy": "antigravity",
    "antigravity": "antigravity",
    "kiro-cli": "kiro",
    "kiro-cli-chat": "kiro",
    "keel-loop": "keel-loop",
    "firstmate": "other",
    "firstmate-worker": "other",
    "firstmate-worke": "other",  # Linux truncates process names to 15 bytes.
}
SHELLS = {"sh", "bash", "dash", "zsh", "fish", "ksh", "ash", "busybox"}


def capture(argv, limit, seconds, ok=(0,)):
    # The probe is sent as a standalone script. The outer runner bounds SSH
    # output, while this helper bounds ps and lsof output on the target host.
    deadline = min(DEADLINE, time.monotonic() + seconds)
    if time.monotonic() >= deadline:
        return None
    try:
        with subprocess.Popen(
            argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL
        ) as process, selectors.DefaultSelector() as selector:
            try:
                selector.register(process.stdout, selectors.EVENT_READ)
                data = bytearray()
                while len(data) <= limit:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not selector.select(remaining):
                        return None
                    chunk = os.read(process.stdout.fileno(), min(8192, limit + 1 - len(data)))
                    if not chunk:
                        status = process.wait(timeout=max(0, deadline - time.monotonic()))
                        return bytes(data) if status in ok else None
                    data.extend(chunk)
            finally:
                if process.poll() is None:
                    process.kill()
    except (OSError, subprocess.TimeoutExpired):
        pass
    return None


def keel_loop(proc):
    try:
        # Inspect argv[0]'s boundary and the fixed subcommand prefix only.
        with (proc / "cmdline").open("rb", buffering=0) as args:
            for _ in range(MAX_PATH_BYTES):
                byte = args.read(1)
                if not byte:
                    return False
                if byte == b"\0":
                    return all(args.read(1) == bytes((byte,)) for byte in b"loop\0")
    except OSError:
        pass
    return False


def is_codex_daemon(words):
    """Return True when argv belongs to a background Codex daemon or helper server."""
    if not words:
        return False
    index = 1
    while index < len(words):
        arg = words[index]
        if arg == "--":
            index += 1
            break
        if arg.startswith("-"):
            if "=" not in arg and arg in CODEX_VALUE_FLAGS:
                index += 2
            else:
                index += 1
            continue
        break
    return index < len(words) and words[index] in CODEX_DAEMON_SUBCOMMANDS


def command_words(pid, linux):
    if linux:
        try:
            with (Path("/proc") / str(pid) / "cmdline").open("rb", buffering=0) as stream:
                raw = stream.read(MAX_PATH_BYTES)
            return [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]
        except OSError:
            return []
    raw = capture(["ps", "-p", str(pid), "-o", "command="], MAX_PATH_BYTES, 0.1)
    text = (raw or b"").decode("utf-8", "replace").strip()
    if not text:
        return []
    try:
        return shlex.split(text)
    except ValueError:
        return text.split()


def harness_for(pid, name, linux):
    harness = HARNESS.get(name)
    if not linux and name == "keel":
        command = capture(["ps", "-p", str(pid), "-o", "command="], MAX_PATH_BYTES, 0.1)
        words = (command or b"").decode("utf-8", "replace").split(None, 2)
        return "keel-loop" if len(words) >= 2 and Path(words[0]).name == "keel" and words[1] == "loop" else None
    if not linux and harness is None and re.fullmatch(r"\d+\.\d+\.\d+", name):
        # Claude Code native binaries on macOS run from versions/<semver>, so ucomm
        # is the version string while comm reports "claude".
        comm = capture(["ps", "-p", str(pid), "-o", "comm="], MAX_PATH_BYTES, 0.1)
        exe = Path((comm or b"").decode("utf-8", "replace").strip()).name
        return "claude" if exe == "claude" else None
    if linux and (harness is not None or name == "keel"):
        proc = Path("/proc") / str(pid)
        try:
            executable = Path(os.readlink(proc / "exe")).name.removesuffix(" (deleted)")
            if executable in SHELLS:
                return None
        except OSError:
            pass
        if name == "keel":
            return "keel-loop" if keel_loop(proc) else None
    if harness == "codex" and is_codex_daemon(command_words(pid, linux)):
        return None
    return harness


def sample_processes(linux, selected_pid=None):
    # Darwin's ucomm and Linux's comm select the kernel name without argv.
    column = "comm" if linux else "ucomm"
    data = capture(["ps", *(["-p", str(selected_pid)] if selected_pid else ["-ax"]), "-o", "pid=", "-o", "stat=", "-o", "etime=", "-o", "pcpu=",
                    "-o", "rss=", "-o", column + "="],
                   MAX_PS_BYTES, 1)
    if data is None:
        raise SystemExit(1)
    workers = []
    for line in data.splitlines():
        if time.monotonic() >= DEADLINE:
            break
        fields = line.decode("ascii", "replace").strip().split(None, 5)
        if len(fields) != 6:
            continue
        pid, status, elapsed, cpu, rss, name = fields
        is_semver = not linux and bool(re.fullmatch(r"\d+\.\d+\.\d+", name))
        if ((name not in HARNESS and name != "keel" and not is_semver)
                or (selected_pid is None and status.startswith(("Z", "X")))
                or not ELAPSED.fullmatch(elapsed)):
            continue
        try:
            pid, cpu, rss = int(pid), float(cpu), int(rss)
        except ValueError:
            continue
        if not 0 < pid < 2**32 or pid == os.getpid() or not math.isfinite(cpu) or cpu < 0 or rss < 0:
            continue
        harness = harness_for(pid, name, linux)
        if harness:
            workers.append(dict(pid=pid, harness=harness, elapsed=elapsed, cpu_percent=cpu,
                                process_status=status, rss_mb=rss // 1024, recently_active=status.startswith("R")))
    workers.sort(key=lambda row: (-row["recently_active"], -row["cpu_percent"], row["pid"]))
    return workers[:MAX_WORKERS]


def process_directories(workers, linux):
    if linux:
        for worker in workers:
            pid = worker["pid"]
            try:
                path = os.readlink("/proc/{}/cwd".format(pid))
                if not path.endswith(" (deleted)"):
                    yield pid, Path(path)
            except OSError:
                pass
        return
    if not workers:
        return
    pids = ",".join(str(worker["pid"]) for worker in workers)
    data = capture(["/usr/sbin/lsof", "-nP", "-a", "-p", pids, "-d", "cwd", "-F0pn"],
                   MAX_WORKERS * (MAX_PATH_BYTES + 32), 1, ok=(0, 1))
    pid = None
    for field in (data or b"").split(b"\0"):
        field = field.lstrip(b"\n")
        if field.startswith(b"p"):
            pid = int(field[1:]) if field[1:].isdigit() else None
        elif pid is not None and field.startswith(b"n/"):
            yield pid, Path(os.fsdecode(field[1:]))


def safe_glass_id(value):
    if not isinstance(value, str) or not value or len(value) > 128:
        return None
    if re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_:-]{0,127}", value) and not SECRET_MARKER.search(value.lower()):
        return value
    return None


def safe_label(value, allow_slash=False):
    pattern = r"[a-zA-Z0-9._/-]{1,96}" if allow_slash else r"[a-zA-Z0-9._-]{1,96}"
    if (re.fullmatch(pattern, value)
            and all(part and part not in (".", "..") and not part.startswith("-")
                    for part in value.split("/"))
            and not SECRET_MARKER.search(value.lower())):
        return value
    return None


def read_git_metadata(path, limit):
    # Never follow a symlink or wait for a device or named pipe at a metadata path.
    if not stat.S_ISREG(path.lstat().st_mode):
        return b""
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb", buffering=0) as source:
        if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
            return b""
        data = source.read(limit + 1)
    return data if len(data) <= limit else b""


def git_directory(path):
    if not path.is_absolute() or ".git" in path.parts or path.resolve(strict=True) != path:
        return None
    for directory in (path, *path.parents):
        dot_git = directory / ".git"
        try:
            mode = dot_git.lstat().st_mode
        except FileNotFoundError:
            continue
        if stat.S_ISDIR(mode):
            return dot_git if (dot_git / "objects").is_dir() and (dot_git / "refs").is_dir() else None
        if not stat.S_ISREG(mode):
            return None
        pointer = read_git_metadata(dot_git, MAX_PATH_BYTES).rstrip(b"\r\n")
        if not pointer.startswith(b"gitdir: ") or len(pointer) == 8:
            return None
        declared = directory / os.fsdecode(pointer[8:])
        target = Path(os.path.abspath(declared))
        if declared.resolve(strict=True) != target or not target.is_dir():
            return None
        if (target / "objects").is_dir() and (target / "refs").is_dir():
            return target
        # A linked worktree has a backlink to the .git file that selected it.
        backlink = read_git_metadata(target / "gitdir", MAX_PATH_BYTES).rstrip(b"\r\n")
        if backlink and Path(os.path.abspath(target / os.fsdecode(backlink))) == dot_git:
            return target
        return None
    return None


def expire_probe(_signum, _frame):
    raise TimeoutError


def git_branch(path):
    # Read only the worktree metadata. Git commands can follow config includes.
    remaining = DEADLINE - time.monotonic()
    if remaining <= 0:
        return None
    signal.setitimer(signal.ITIMER_REAL, min(1, remaining))
    try:
        directory = git_directory(path)
        if directory is not None:
            head = read_git_metadata(directory / "HEAD", 128).rstrip(b"\r\n")
            prefix = b"ref: refs/heads/"
            if head.startswith(prefix):
                return safe_label(head[len(prefix):].decode("ascii", "replace"), allow_slash=True)
    except (OSError, RuntimeError, ValueError):
        pass
    finally:
        signal.setitimer(signal.ITIMER_REAL, max(0.001, HARD_DEADLINE - time.monotonic()))
    return None


ALLOWLISTED_ENV_KEYS = (
    "REX_SESSION",
    "REX_BLOCK",
    "OMNIGENT_SESSION",
    "HERDR_WORKSPACE",
    "TMUX",
    "KEEL_LOOP_ITERATION",
    "KEEL_MILESTONE",
)


def read_allowlisted_env(pid, linux):
    found = {}
    if linux:
        path = Path("/proc") / str(pid) / "environ"
        try:
            if not stat.S_ISREG(path.lstat().st_mode):
                return found
            fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
            with os.fdopen(fd, "rb", buffering=0) as stream:
                raw = stream.read(32 * 1024)
            for entry in raw.split(b"\0"):
                if b"=" not in entry:
                    continue
                key_b, val_b = entry.split(b"=", 1)
                key = key_b.decode("ascii", "ignore")
                if key in ALLOWLISTED_ENV_KEYS:
                    found[key] = val_b.decode("utf-8", "ignore")[:256]
        except OSError:
            pass
        return found

    if time.monotonic() >= DEADLINE:
        return found
    raw = capture(["ps", "eww", "-p", str(pid), "-o", "command="], 32 * 1024, 0.08)
    if not raw:
        return found
    text = raw.decode("utf-8", "replace")[:32 * 1024]
    pattern = r"\b(" + "|".join(ALLOWLISTED_ENV_KEYS) + r")=([^\s]+)"
    for match in re.finditer(pattern, text):
        found[match.group(1)] = match.group(2)[:256]
    return found


def build_process_tree(linux):
    if linux:
        return {}
    raw = capture(["ps", "-ax", "-o", "pid=,ppid=,ucomm="], MAX_PS_BYTES, 0.25)
    if not raw:
        return {}
    tree = {}
    for line in raw.splitlines():
        parts = line.decode("ascii", "replace").strip().split(None, 2)
        if len(parts) != 3:
            continue
        try:
            pid, ppid = int(parts[0]), int(parts[1])
        except ValueError:
            continue
        if pid > 0 and ppid >= 0:
            tree[pid] = (ppid, parts[2].strip())
    return tree


def ancestor_chain(pid, linux, tree, max_hops=6):
    chain = []
    cur = pid
    for _ in range(max_hops):
        if time.monotonic() >= DEADLINE:
            break
        if linux:
            try:
                with (Path("/proc") / str(cur) / "stat").open("rb") as fh:
                    stat_txt = fh.read(1024).decode("utf-8", "replace")
                rparen = stat_txt.rfind(")")
                if rparen < 0:
                    break
                comm = stat_txt[stat_txt.find("(") + 1:rparen]
                after = stat_txt[rparen + 2:].split()
                ppid = int(after[1]) if len(after) > 1 else 0
            except (OSError, ValueError):
                break
            words = command_words(cur, True)
            chain.append((cur, comm, words))
            if ppid <= 1 or ppid == cur:
                break
            cur = ppid
        else:
            node = tree.get(cur)
            if not node:
                break
            ppid, comm = node
            words = command_words(cur, False) if cur == pid or comm in ("login", "keel", "rex", "omnigent", "herdr", "tmux") else []
            chain.append((cur, comm, words))
            if ppid <= 1 or ppid == cur:
                break
            cur = ppid
    return chain


def active_loop_state():
    home = Path.home()
    leased_pids = set()
    leased_dirs = set()
    leases_file = home / ".keel/worker-leases/leases.json"
    try:
        if leases_file.exists() and stat.S_ISREG(leases_file.lstat().st_mode):
            data = read_git_metadata(leases_file, 64 * 1024)
            rows = json.loads(data.decode("utf-8", "replace")) if data else []
            if isinstance(rows, list):
                for row in rows[:64]:
                    if isinstance(row, dict) and isinstance(row.get("owner_pid"), int):
                        if row.get("state") not in ("released", "expired", "failed"):
                            leased_pids.add(row["owner_pid"])
    except (OSError, ValueError):
        pass
    milestones_dir = home / ".keel/milestones"
    try:
        if milestones_dir.is_dir() and not milestones_dir.is_symlink():
            with os.scandir(milestones_dir) as entries:
                for index, entry in enumerate(entries):
                    if index >= 32 or time.monotonic() >= DEADLINE:
                        break
                    if not entry.is_dir(follow_symlinks=False):
                        continue
                    mdir = Path(entry.path)
                    if not (mdir / "loop.lock").exists():
                        continue
                    state_path = mdir / "state.json"
                    if state_path.exists() and stat.S_ISREG(state_path.lstat().st_mode):
                        raw = read_git_metadata(state_path, 32 * 1024)
                        state = json.loads(raw.decode("utf-8", "replace")) if raw else {}
                        if isinstance(state, dict):
                            for key in ("repo", "worktree"):
                                val = state.get(key)
                                if isinstance(val, str) and val.startswith("/"):
                                    leased_dirs.add(val)
    except (OSError, ValueError):
        pass
    return leased_pids, leased_dirs


def classify_glass(env, chain):
    if "OMNIGENT_SESSION" in env:
        return "omnigent", safe_glass_id(env["OMNIGENT_SESSION"])
    if any(
        comm == "omnigent" or any(Path(w).name == "omnigent" or "omnigent" in w for w in words[:4])
        for _, comm, words in chain
    ):
        return "omnigent", None
    if "REX_SESSION" in env or "REX_BLOCK" in env:
        session = safe_glass_id(env.get("REX_SESSION", "")) or safe_glass_id(env.get("REX_BLOCK", ""))
        return "rex", session
    if any(
        comm == "rex" or any("rex-login" in w or Path(w).name == "rex" for w in words[:6])
        for _, comm, words in chain
    ):
        return "rex", None
    if "HERDR_WORKSPACE" in env:
        return "herdr", safe_glass_id(env["HERDR_WORKSPACE"])
    if any(
        comm == "herdr" or any(Path(w).name == "herdr" for w in words[:4])
        for _, comm, words in chain
    ):
        return "herdr", None
    if "TMUX" in env or any(comm == "tmux" for _, comm, _ in chain):
        return "tmux", None
    return "cli", None


def lifecycle_evidence(worker, events):
    # Only explicit status events establish transitions; prose is not evidence.
    latest = next((event for event in reversed(events) if event.get("kind") == "status"), {})
    status = latest.get("preview", "")
    for field in ("reaped", "draining", "recovering", "restarting", "human_driving", "approval_wait"):
        worker[field] = status == field
    worker["starting"] = status == "task_started"
    elapsed = worker.get("elapsed", "")
    try:
        days, clock = elapsed.split("-", 1) if "-" in elapsed else ("0", elapsed)
        parts = [int(part) for part in clock.split(":")]
        seconds = 0
        for part in parts:
            seconds = seconds * 60 + part
        worker["elapsed_s"] = int(days) * 86400 + seconds
    except ValueError:
        worker["elapsed_s"] = 16


def lifecycle_state(worker, complete):
    status = worker.get("process_status", "")
    if worker.get("reaped") or status.startswith("X"):
        return "stopped"
    if worker.get("draining") or status.startswith(("T", "Z")):
        return "stopping"
    if worker.get("recovering") or worker.get("restarting"):
        return "recovering"
    if worker.get("human_driving") or worker.get("approval_wait"):
        return "needs_captain"
    if not complete or worker.get("harness") == "other":
        return "unknown"
    if worker.get("recently_active") or worker.get("cpu_percent", 0) > 0.5:
        return "working"
    if worker.get("starting") and worker.get("elapsed_s", 16) <= 15:
        return "starting"
    return "waiting"


def roster():
    linux = sys.platform.startswith("linux")
    if not linux and sys.platform != "darwin":
        raise SystemExit(1)
    # Keep a remote probe bounded even when the SSH client disconnects.
    signal.signal(signal.SIGALRM, expire_probe)
    signal.setitimer(signal.ITIMER_REAL, max(0.001, HARD_DEADLINE - time.monotonic()))
    workers = sample_processes(linux)
    directories = dict(process_directories(workers, linux))
    tree = build_process_tree(linux) if workers and time.monotonic() < DEADLINE else {}
    leased_pids, leased_dirs = active_loop_state() if workers and time.monotonic() < DEADLINE else (set(), set())
    branches = {}
    transcript_budget = [8]
    for worker in workers:
        pid = worker["pid"]
        path = directories.get(pid)
        if path is not None and time.monotonic() < DEADLINE:
            worker["worktree"] = safe_label(path.name)
            if path not in branches:
                branches[path] = git_branch(path)
            worker["branch"] = branches[path]
            try:
                events = find_activity(worker["harness"], path, 16 * 1024, transcript_budget)
                worker["current_action"], worker["last_tool"] = current_activity(events)
                lifecycle_evidence(worker, events)
            except (OSError, ValueError, RuntimeError, TimeoutError):
                pass
        if time.monotonic() < DEADLINE:
            env = read_allowlisted_env(pid, linux)
            chain = ancestor_chain(pid, linux, tree)
            glass_kind, glass_session = classify_glass(env, chain)
            worker["glass_kind"] = glass_kind
            if glass_session:
                worker["glass_session"] = glass_session
            has_lease = (
                worker["harness"] == "keel-loop"
                or pid in leased_pids
                or "KEEL_LOOP_ITERATION" in env
                or "KEEL_MILESTONE" in env
                or (path is not None and str(path) in leased_dirs)
                or any(
                    comm == "keel" and len(words) >= 2 and words[1] == "loop"
                    for _, comm, words in chain
                )
            )
            if has_lease:
                worker["has_loop_lease"] = True
    for worker in workers:
        worker["probe_complete"] = worker["pid"] in directories and time.monotonic() < DEADLINE
        worker["lifecycle"] = lifecycle_state(worker, worker["probe_complete"])
        worker["project"] = worker.get("worktree")
        worker.pop("process_status", None)
        for field in ("reaped", "draining", "recovering", "restarting", "human_driving", "approval_wait", "starting", "elapsed_s"):
            worker.pop(field, None)
    output = json.dumps(workers, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    for worker in reversed(workers):
        if len(output.encode()) <= 32 * 1024:
            break
        worker.pop("current_action", None)
        worker.pop("last_tool", None)
        worker.pop("glass_session", None)
        output = json.dumps(workers, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    print(output)


if __name__ == "__main__":
    if len(sys.argv) > 2:
        activity_main(int(sys.argv[2]))
    else:
        roster()
