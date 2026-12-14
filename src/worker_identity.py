"""Read one bounded snapshot of kernel process births and the same-boot clock."""
import ctypes
import errno
import json
import struct
import sys
import time


def small(path, limit):
    with open(path, "rb", buffering=0) as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError("oversized kernel record")
    return data


def linux_process(pid):
    try:
        stat = small("/proc/%d/stat" % pid, 4096)
    except (FileNotFoundError, ProcessLookupError):
        return None
    # comm is parenthesized and may contain whitespace and closing parentheses.
    fields = stat.rsplit(b") ", 1)[1].split()
    return None if fields[0] == b"Z" else [int(fields[2]), int(fields[19])]


def darwin_process(pid):
    # Darwin's fixed PROC_PIDTBSDINFO ABI in sys/proc_info.h, including timeval.
    layout = struct.Struct("=12I48s6I2Q")
    buf = ctypes.create_string_buffer(layout.size)
    n = proc_info(pid, 3, 0, buf, len(buf))
    if not n and ctypes.get_errno() == errno.ESRCH:
        return None
    if n != layout.size:
        raise OSError(ctypes.get_errno(), "proc_pidinfo")
    fields = layout.unpack(buf.raw)
    if fields[3] != pid:
        raise ValueError("kernel PID mismatch")
    # SZOMB in Darwin sys/proc.h. An exited owner can still have descendants.
    return None if fields[1] == 5 else [fields[14], fields[-2] * 1_000_000 + fields[-1]]


if sys.platform == "darwin":
    libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    proc_info = libc.proc_pidinfo
    proc_info.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_uint64,
                          ctypes.c_void_p, ctypes.c_int)
    buf = ctypes.create_string_buffer(64)
    size = ctypes.c_size_t(len(buf))
    if libc.sysctlbyname(b"kern.bootsessionuuid", buf, ctypes.byref(size), None, 0):
        raise OSError(ctypes.get_errno(), "kern.bootsessionuuid")
    boot_id = buf.value.decode("ascii")
    clock = time.monotonic_ns()
    observe = darwin_process
elif sys.platform.startswith("linux"):
    boot_id = small("/proc/sys/kernel/random/boot_id", 64).decode("ascii").strip()
    clock = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
    observe = linux_process
else:
    raise RuntimeError("unsupported process identity provider")
processes = {}
for arg in sys.argv[1:]:
    boot, pid = arg.split("/")
    if boot and boot != boot_id:
        continue
    try:
        processes[pid] = observe(int(pid))
    except PermissionError:
        # An inaccessible PID is unknown. Never report it as gone.
        continue
print(json.dumps(dict(boot_id=boot_id, boot_ns=clock, epoch_s=int(time.time()),
                      processes=processes)))
