"""Emit worker metadata from a single Linux or macOS host."""

import json
import math
import os
import re
import selectors
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import TYPE_CHECKING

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
    if not linux or (harness is None and name != "keel"):
        return harness
    proc = Path("/proc") / str(pid)
    try:
        executable = Path(os.readlink(proc / "exe")).name.removesuffix(" (deleted)")
        if executable in SHELLS:
            return None
    except OSError:
        pass
    if name == "keel" and keel_loop(proc):
        return "keel-loop"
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
        if ((name not in HARNESS and name != "keel" and not is_semver) or status.startswith(("Z", "X"))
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
                                rss_mb=rss // 1024, recently_active=status.startswith("R")))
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


def roster():
    linux = sys.platform.startswith("linux")
    if not linux and sys.platform != "darwin":
        raise SystemExit(1)
    # Keep a remote probe bounded even when the SSH client disconnects.
    signal.signal(signal.SIGALRM, expire_probe)
    signal.setitimer(signal.ITIMER_REAL, max(0.001, HARD_DEADLINE - time.monotonic()))
    workers = sample_processes(linux)
    directories = dict(process_directories(workers, linux))
    branches = {}
    transcript_budget = [8]
    for worker in workers:
        path = directories.get(worker["pid"])
        if path is None or time.monotonic() >= DEADLINE:
            continue
        worker["worktree"] = safe_label(path.name)
        if path not in branches:
            branches[path] = git_branch(path)
        worker["branch"] = branches[path]
        try:
            events = find_activity(worker["harness"], path, 16 * 1024, transcript_budget)
            worker["current_action"], worker["last_tool"] = current_activity(events)
        except (OSError, ValueError, RuntimeError, TimeoutError):
            pass
    output = json.dumps(workers, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    for worker in reversed(workers):
        if len(output.encode()) <= 32 * 1024:
            break
        worker.pop("current_action", None)
        worker.pop("last_tool", None)
        output = json.dumps(workers, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    print(output)


if __name__ == "__main__":
    if len(sys.argv) > 2:
        activity_main(int(sys.argv[2]))
    else:
        roster()
