"""Validate and remove only a bounded, descriptor-relative Keel scratch tree."""
import os
import stat
import sys
from contextlib import ExitStack

# Limit one task's inventory and recursion depth while keeping open fds O(depth).
MAX_ENTRIES = 16384
MAX_DEPTH = 32
DIR = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


def mount_id(fd):
    if not sys.platform.startswith("linux"):
        return None
    # st_dev is identical on a bind mount of the same filesystem.
    with open("/proc/self/fdinfo/%d" % fd, "rb") as stream:
        info = stream.read(4097)
    if len(info) <= 4096:
        for line in info.splitlines():
            if line.startswith(b"mnt_id:"):
                return int(line.split()[1])
    raise ValueError("cannot verify mount identity")


def walk_tree(parent, name, depth, device, mount, count, apply):
    count[0] += 1
    if count[0] > MAX_ENTRIES or depth > MAX_DEPTH:
        raise ValueError("scratch tree exceeds cleanup budget")
    info = os.stat(name, dir_fd=parent, follow_symlinks=False)
    if info.st_dev != device:
        raise ValueError("scratch tree crosses filesystem")
    is_dir = stat.S_ISDIR(info.st_mode)
    if not is_dir and not stat.S_ISREG(info.st_mode):
        raise ValueError("unexpected scratch entry type")
    if is_dir:
        fd = os.open(name, DIR, dir_fd=parent)
        try:
            if mount_id(fd) != mount or not os.path.samestat(info, os.fstat(fd)):
                raise ValueError("scratch directory changed")
            if apply and (stat.S_IMODE(info.st_mode) & 0o700) != 0o700:
                os.fchmod(fd, stat.S_IMODE(info.st_mode) | 0o700)
            with os.scandir(fd) as children:
                child_names = [child.name for child in children]
            for child_name in child_names:
                walk_tree(fd, child_name, depth + 1, device, mount, count, apply)
        finally:
            os.close(fd)
        if apply:
            if not os.path.samestat(info, os.stat(name, dir_fd=parent, follow_symlinks=False)):
                raise ValueError("scratch directory changed")
            os.rmdir(name, dir_fd=parent)
    elif apply:
        if not os.path.samestat(info, os.stat(name, dir_fd=parent, follow_symlinks=False)):
            raise ValueError("scratch entry changed")
        os.unlink(name, dir_fd=parent)


def clean(root, task, apply):
    if not root.startswith("/") or not task.isascii() or not task.replace("-", "").isalnum():
        raise ValueError("invalid scratch root or task")
    with ExitStack() as stack:
        parent = os.open("/", DIR)
        stack.callback(os.close, parent)
        for part in root.split("/")[1:]:
            if part in ("", ".", ".."):
                raise ValueError("invalid scratch root component")
            try:
                parent = os.open(part, DIR, dir_fd=parent)
            except FileNotFoundError:
                return
            stack.callback(os.close, parent)
        try:
            os.stat(task, dir_fd=parent, follow_symlinks=False)
        except FileNotFoundError:
            return
        device = os.fstat(parent).st_dev
        mount = mount_id(parent)
        # Validate the entire tree read-only first so unsafe entries fail closed before any removal.
        walk_tree(parent, task, 0, device, mount, [0], False)
        if apply:
            walk_tree(parent, task, 0, device, mount, [0], True)


clean(sys.argv[1], sys.argv[2], sys.argv[3] == "apply")
