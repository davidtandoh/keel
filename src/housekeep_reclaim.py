"""Validate and remove only a bounded, descriptor-relative Tier 1 housekeeping directory."""
import os
import stat
import sys
from contextlib import ExitStack

DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | getattr(os, "O_NOFOLLOW", 0)


def walk_tree(parent_fd, name, depth, max_depth, device, count, max_entries, apply):
    count[0] += 1
    if count[0] > max_entries or depth > max_depth:
        raise ValueError("housekeeping target exceeds bounded entry or depth limit")
    info = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
    if stat.S_ISLNK(info.st_mode):
        raise ValueError("symlink target refused")
    if info.st_dev != device:
        raise ValueError("target crosses filesystem boundary")
    is_dir = stat.S_ISDIR(info.st_mode)
    if not is_dir and not stat.S_ISREG(info.st_mode):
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
            for child_name in child_names:
                walk_tree(fd, child_name, depth + 1, max_depth, device, count, max_entries, apply)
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


def reclaim(root, target, max_entries, max_depth, apply):
    if not root.startswith("/") or not target.startswith("/"):
        raise ValueError("paths must be absolute")
    root_parts = [p for p in root.split("/") if p]
    target_parts = [p for p in target.split("/") if p]
    if len(target_parts) <= len(root_parts) or target_parts[: len(root_parts)] != root_parts:
        raise ValueError("target escapes root")
    rel_parts = target_parts[len(root_parts) :]
    if any(part in ("", ".", "..") for part in [*root_parts, *rel_parts]):
        raise ValueError("invalid path segment")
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
        device = os.fstat(parent_fd).st_dev
        # Phase 1: validate entire tree read-only first; any symlink aborts before any deletion.
        walk_tree(parent_fd, target_name, 0, max_depth, device, [0], max_entries, False)
        if apply:
            walk_tree(parent_fd, target_name, 0, max_depth, device, [0], max_entries, True)


reclaim(
    sys.argv[1],
    sys.argv[2],
    int(sys.argv[3]),
    int(sys.argv[4]),
    sys.argv[5] == "apply",
)
