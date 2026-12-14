"""Keep a member of a Keel process group available for birth-fenced teardown."""
from contextlib import closing
import os
import select
import signal
import socket
import stat
import sys

# Give the worker a chance to finish after TERM. The caller bounds the whole RPC.
TERM_SECONDS = 2
ENDPOINT = "worker-group.sock"


def wait_owner(pid):
    try:
        if sys.platform == "darwin":
            with closing(select.kqueue()) as queue:
                event = select.kevent(pid, filter=select.KQ_FILTER_PROC,
                                      flags=select.KQ_EV_ADD, fflags=select.KQ_NOTE_EXIT)
                queue.control([event], 1, TERM_SECONDS)
        else:
            fd = os.pidfd_open(pid)
            try:
                select.select([fd], [], [], TERM_SECONDS)
            finally:
                os.close(fd)
    except (ProcessLookupError, FileNotFoundError):
        pass


def guard(server, fence, pgid):
    # Stay in the original group from fork until teardown. If the leader exits,
    # group membership still proves ownership and prevents PGID recycling.
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    while True:
        conn, _ = server.accept()
        with conn:
            conn.settimeout(3)
            try:
                if conn.makefile("rb").readline(256) != fence:
                    continue
            except OSError:
                continue
            os.killpg(pgid, signal.SIGTERM)
            wait_owner(pgid)
            # Keep the group pinned while moving the responder out of the KILL.
            anchor = os.fork()
            if anchor == 0:
                while True:
                    signal.pause()
            os.setpgid(0, 0)
            os.killpg(pgid, signal.SIGKILL)
            _, status = os.waitpid(anchor, 0)
            if not os.WIFSIGNALED(status) or os.WTERMSIG(status) != signal.SIGKILL:
                raise RuntimeError("group termination unconfirmed")
            os.unlink(ENDPOINT)
            conn.sendall(b"reaped\n")
            return


def launch(directory, fence, argv):
    pgid = os.getpgrp()
    if pgid != os.getpid():
        raise ValueError("worker is not its group leader")
    cwd = os.open(".", os.O_RDONLY)
    os.chdir(directory)
    server = socket.socket(socket.AF_UNIX)
    server.bind(ENDPOINT)
    os.chmod(ENDPOINT, 0o600)
    server.listen(1)
    if os.fork() == 0:
        os.close(cwd)
        # The guard retains only the control socket, never a job log or stdin.
        with open(os.devnull, "r+b", buffering=0) as devnull:
            for fd in (0, 1, 2):
                os.dup2(devnull.fileno(), fd)
        try:
            guard(server, fence, pgid)
        finally:
            os._exit(0)
    server.close()
    os.fchdir(cwd)
    os.close(cwd)
    os.execvp(argv[0], argv)


def stop(directory, fence, pgid):
    os.chdir(directory)
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(TERM_SECONDS + 2)
        try:
            if not stat.S_ISSOCK(os.lstat(ENDPOINT).st_mode):
                raise ValueError("invalid worker control socket")
            conn.connect(ENDPOINT)
        except (FileNotFoundError, ConnectionRefusedError):
            # No guard and no group is a completed (or never started) teardown.
            try:
                os.killpg(pgid, 0)
            except ProcessLookupError:
                return
            raise RuntimeError("live process group has no matching guard")
        conn.sendall(fence)
        if conn.makefile("rb").readline(16) != b"reaped\n":
            raise RuntimeError("missing group teardown acknowledgement")


mode, directory, identity = sys.argv[1:4]
fence = identity.encode("ascii") + b"\n"
if mode == "launch":
    launch(directory, fence, sys.argv[4:])
elif mode == "stop":
    stop(directory, fence, int(sys.argv[4]))
else:
    raise ValueError("invalid group operation")
