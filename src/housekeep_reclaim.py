"""Validate and remove only a bounded, descriptor-relative Tier 1 housekeeping directory."""
import json
import os
import selectors
import stat
import subprocess
import sys
import time
from contextlib import ExitStack

DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | getattr(os, "O_NOFOLLOW", 0)
FILE_FLAGS = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
MAX_LEASE_BYTES = 256 * 1024
MAX_LEASE_FILES = 1024
MAX_GIT_OUTPUT_BYTES = 64 * 1024
GIT_QUERY_SECONDS = 2


def _norm(path):
    return os.path.normpath(os.path.realpath(path))


def _check_no_symlinks_under(root, path):
    if not root.startswith("/") or not path.startswith("/"):
        raise ValueError("paths must be absolute")
    root_parts = [p for p in root.split("/") if p]
    target_parts = [p for p in path.split("/") if p]
    if len(target_parts) < len(root_parts) or target_parts[: len(root_parts)] != root_parts:
        raise ValueError("path escapes root")
    if any(part in ("", ".", "..") for part in target_parts):
        raise ValueError("invalid path segment")
    cursor = "/"
    for part in target_parts:
        cursor = os.path.join(cursor, part)
        try:
            info = os.stat(cursor, follow_symlinks=False)
        except FileNotFoundError:
            return False
        if stat.S_ISLNK(info.st_mode):
            raise ValueError("symlink encountered in validated path")
    return True


def _read_bounded_regular(path, limit):
    fd = os.open(path, FILE_FLAGS)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("expected regular file")
        if info.st_size > limit:
            raise ValueError("file exceeds size limit")
        data = bytearray()
        while len(data) <= limit:
            chunk = os.read(fd, 8192)
            if not chunk:
                break
            data.extend(chunk)
        if len(data) > limit:
            raise ValueError("file exceeds size limit")
        return bytes(data)
    finally:
        os.close(fd)


def _overlaps(target, lease_path):
    lease = _norm(lease_path)
    return os.path.commonpath([target, lease]) in (target, lease)


def revalidate_no_active_lease(root, target, policy):
    norm_target = _norm(target)
    state_dir = policy.get("state_dir")
    if state_dir:
        leases_file = os.path.join(state_dir, "worker-leases", "leases.json")
        if _check_no_symlinks_under(state_dir, leases_file):
            raw = _read_bounded_regular(leases_file, MAX_LEASE_BYTES)
            records = json.loads(raw)
            if not isinstance(records, list):
                raise ValueError("invalid worker leases payload")
            for rec in records:
                if not isinstance(rec, dict):
                    raise ValueError("invalid worker lease record")
                if rec.get("state") == "reaped":
                    continue
                ephemeral = rec.get("ephemeral_dir")
                if isinstance(ephemeral, str) and _overlaps(norm_target, ephemeral):
                    raise ValueError("active worker lease protects target")

    for lease_dir in policy.get("lease_dirs") or []:
        if not lease_dir or not os.path.exists(lease_dir):
            continue
        info = os.stat(lease_dir, follow_symlinks=False)
        if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
            raise ValueError("lease directory is unsafe")
        fd = os.open(lease_dir, DIR_FLAGS)
        try:
            with os.scandir(fd) as entries:
                names = sorted(entry.name for entry in entries if entry.name.endswith(".json"))
        finally:
            os.close(fd)
        if len(names) > MAX_LEASE_FILES:
            raise ValueError("lease directory exceeds file limit")
        for name in names:
            lease_path = os.path.join(lease_dir, name)
            item_info = os.stat(lease_path, follow_symlinks=False)
            if stat.S_ISLNK(item_info.st_mode) or not stat.S_ISREG(item_info.st_mode):
                raise ValueError("unsafe lease entry")
            snippet = json.loads(_read_bounded_regular(lease_path, MAX_LEASE_BYTES))
            lease_target = snippet.get("path") if isinstance(snippet, dict) else None
            if isinstance(lease_target, str) and _overlaps(norm_target, lease_target):
                raise ValueError("active worktree lease protects target")


def _run_git_status_bounded(target_abs, env):
    proc = subprocess.Popen(
        ["git", "-C", target_abs, "-c", "core.fsmonitor=false", "status",
         "--porcelain", "--ignored", "--untracked-files=all"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
    )
    sel = selectors.DefaultSelector()
    stdout_buf = bytearray()
    stderr_buf = bytearray()
    deadline = time.monotonic() + GIT_QUERY_SECONDS
    try:
        sel.register(proc.stdout, selectors.EVENT_READ, data="stdout")
        sel.register(proc.stderr, selectors.EVENT_READ, data="stderr")
        while sel.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                proc.kill()
                raise ValueError("git status timed out before reclaim")
            events = sel.select(remaining)
            if not events:
                proc.kill()
                raise ValueError("git status timed out before reclaim")
            for key, _ in events:
                chunk = os.read(key.fd, 8192)
                if not chunk:
                    sel.unregister(key.fileobj)
                    continue
                target_buf = stdout_buf if key.data == "stdout" else stderr_buf
                if len(target_buf) + len(chunk) > MAX_GIT_OUTPUT_BYTES:
                    proc.kill()
                    raise ValueError("git status output exceeded 64 KiB cap")
                target_buf.extend(chunk)
        remaining = max(0.01, deadline - time.monotonic())
        returncode = proc.wait(timeout=remaining)
    except BaseException:
        try:
            proc.kill()
        except OSError:
            pass
        try:
            proc.wait(timeout=0.2)
        except Exception:
            pass
        raise
    finally:
        sel.close()
        for pipe in (proc.stdout, proc.stderr):
            if pipe is not None:
                try:
                    pipe.close()
                except OSError:
                    pass
    return returncode, bytes(stdout_buf)


def revalidate_worktree(parent_fd, target_name, target_abs, kind):
    if kind in ("dir", "scratch_dir", "build_dir"):
        return
    if kind != "clean_worktree":
        raise ValueError(f"refusing worktree reclaim with uncertain git status ({kind})")
    dir_fd = os.open(target_name, DIR_FLAGS, dir_fd=parent_fd)
    try:
        try:
            git_info = os.stat(".git", dir_fd=dir_fd, follow_symlinks=False)
        except FileNotFoundError:
            raise ValueError("missing .git marker in worktree")
        if stat.S_ISLNK(git_info.st_mode):
            raise ValueError("symlink .git marker refused")
        if stat.S_ISDIR(git_info.st_mode):
            raise ValueError("primary checkout .git directory refused")
        if not stat.S_ISREG(git_info.st_mode):
            raise ValueError("unsupported .git marker type")
        env = os.environ.copy()
        for key in (
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_CONFIG",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
        ):
            env.pop(key, None)
        env["GIT_OPTIONAL_LOCKS"] = "0"
        returncode, stdout = _run_git_status_bounded(target_abs, env)
        if returncode != 0 or stdout:
            raise ValueError("worktree is dirty or git status failed before reclaim")
    finally:
        os.close(dir_fd)


def refuse_guarded_entries(dir_fd, names, guard):
    """Refuse a directory that holds a repository or state Keel does not understand."""
    if any(name.lower() == ".git" for name in names) or {"HEAD", "objects", "refs"} <= set(names):
        raise ValueError("container_with_nested_repos: nested Git repository or worktree refused")
    known = set(guard.get("dependency_locks") or [])
    state_names = set(guard.get("state_names") or [])
    suffixes = tuple(guard.get("state_suffixes") or [])
    for name in names:
        lowered = name.lower()
        if lowered not in known and (lowered in state_names or lowered.endswith(suffixes)):
            raise ValueError("container_with_state_files: unrecognised state or lock entry refused")
        if guard.get("refuse_directory_links"):
            if not stat.S_ISLNK(os.stat(name, dir_fd=dir_fd, follow_symlinks=False).st_mode):
                continue
            try:
                linked = os.stat(name, dir_fd=dir_fd)
            except FileNotFoundError:
                continue
            if stat.S_ISDIR(linked.st_mode):
                raise ValueError("nested_scan_incomplete: directory symlink refused")


def walk_tree(parent_fd, name, depth, max_depth, device, count, max_entries, apply, guard=None):
    count[0] += 1
    if count[0] > max_entries or depth > max_depth:
        raise ValueError("housekeeping target exceeds bounded entry or depth limit")
    info = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
    if stat.S_ISLNK(info.st_mode) and depth == 0:
        raise ValueError("symlink target refused")
    if info.st_dev != device:
        raise ValueError("target crosses filesystem boundary")
    is_dir = stat.S_ISDIR(info.st_mode)
    # Internal symlinks, FIFOs and sockets are unlinked as directory entries
    # (unlinkat never follows a link), so nothing outside the target is touched.
    unlinkable = (stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode)
                  or stat.S_ISFIFO(info.st_mode) or stat.S_ISSOCK(info.st_mode))
    if not is_dir and not unlinkable:
        raise ValueError("unsupported entry type in housekeeping target")
    if is_dir:
        fd = os.open(name, DIR_FLAGS, dir_fd=parent_fd)
        try:
            if not os.path.samestat(info, os.fstat(fd)):
                raise ValueError("directory identity changed")
            if apply and (stat.S_IMODE(info.st_mode) & 0o700) != 0o700:
                os.fchmod(fd, stat.S_IMODE(info.st_mode) | 0o700)
            with os.scandir(fd) as children:
                child_names = sorted(child.name for child in children)
            if guard is not None:
                refuse_guarded_entries(fd, child_names, guard)
            for child_name in child_names:
                walk_tree(fd, child_name, depth + 1, max_depth, device, count, max_entries, apply,
                          guard)
        finally:
            os.close(fd)
        if apply:
            if not os.path.samestat(info, os.stat(name, dir_fd=parent_fd, follow_symlinks=False)):
                raise ValueError("directory identity changed before rmdir")
            os.rmdir(name, dir_fd=parent_fd)
    elif apply:
        if not os.path.samestat(info, os.stat(name, dir_fd=parent_fd, follow_symlinks=False)):
            raise ValueError("file identity changed before unlink")
        os.unlink(name, dir_fd=parent_fd)


def reclaim(root, target, max_entries, max_depth, apply, policy=None):
    if not root.startswith("/") or not target.startswith("/"):
        raise ValueError("paths must be absolute")
    root_parts = [p for p in root.split("/") if p]
    target_parts = [p for p in target.split("/") if p]
    if len(target_parts) <= len(root_parts) or target_parts[: len(root_parts)] != root_parts:
        raise ValueError("target escapes root")
    rel_parts = target_parts[len(root_parts) :]
    if any(part in ("", ".", "..") for part in [*root_parts, *rel_parts]):
        raise ValueError("invalid path segment")
    policy = policy or {}
    kind = policy.get("kind", "dir")
    guard = policy.get("guard")
    if kind in ("scratch_dir", "build_dir") and not isinstance(guard, dict):
        raise ValueError("missing content guard for reclaim target")
    revalidate_no_active_lease(root, target, policy)
    with ExitStack() as stack:
        root_fd = os.open("/", DIR_FLAGS)
        stack.callback(os.close, root_fd)
        for part in root_parts:
            root_fd = os.open(part, DIR_FLAGS, dir_fd=root_fd)
            stack.callback(os.close, root_fd)
        parent_fd = root_fd
        for part in rel_parts[:-1]:
            parent_fd = os.open(part, DIR_FLAGS, dir_fd=parent_fd)
            stack.callback(os.close, parent_fd)
        target_name = rel_parts[-1]
        try:
            info = os.stat(target_name, dir_fd=parent_fd, follow_symlinks=False)
        except FileNotFoundError:
            return
        if stat.S_ISLNK(info.st_mode):
            raise ValueError("symlink target refused")
        revalidate_worktree(parent_fd, target_name, target, kind)
        device = os.fstat(parent_fd).st_dev
        # Phase 1: validate the entire tree read-only first; a symlinked root,
        # device file, or filesystem crossing aborts before any deletion.
        walk_tree(parent_fd, target_name, 0, max_depth, device, [0], max_entries, False, guard)
        if apply:
            revalidate_no_active_lease(root, target, policy)
            revalidate_worktree(parent_fd, target_name, target, kind)
            walk_tree(parent_fd, target_name, 0, max_depth, device, [0], max_entries, True, guard)


_policy = json.loads(sys.argv[6]) if len(sys.argv) > 6 else {}
reclaim(
    sys.argv[1],
    sys.argv[2],
    int(sys.argv[3]),
    int(sys.argv[4]),
    sys.argv[5] == "apply",
    _policy,
)
