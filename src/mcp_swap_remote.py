import os
import sys
import time
import json

root = "/sys/fs/cgroup"


def value(path):
    try:
        with open(path) as f:
            s = f.read(65)
        return (
            int(s)
            if len(s) < 65
            and s.endswith("\n")
            and s.strip().isascii()
            and s.strip().isdigit()
            and int(s) < 2**64
            else None
        )
    except OSError:
        return None


start = time.monotonic()
out = {"status": "unsupported", "available": False}
if not os.path.isfile(root + "/cgroup.controllers"):
    print(json.dumps(out))
    sys.exit()
out = {"status": "sampled", "truncated": False, "unavailable_entries": 0}
info = {}
try:
    with open("/proc/meminfo") as f:
        lines = f.read(8193)
    if len(lines) <= 8192:
        for line in lines.splitlines():
            w = line.split()
            if (
                len(w) == 3
                and w[0] in ("SwapTotal:", "SwapFree:", "MemAvailable:")
                and w[1].isascii()
                and w[1].isdigit()
                and w[2] == "kB"
            ):
                info[w[0]] = int(w[1]) * 1024
except OSError:
    pass
out["swap_total_bytes"] = info.get("SwapTotal:")
out["ram_available_bytes"] = info.get("MemAvailable:")
if (
    "SwapTotal:" in info
    and "SwapFree:" in info
    and info["SwapFree:"] <= info["SwapTotal:"]
):
    out["swap_used_bytes"] = info["SwapTotal:"] - info["SwapFree:"]
try:
    with open("/proc/pressure/memory") as f:
        lines = f.read(2049)
    if len(lines) <= 2048:
        for line in lines.splitlines():
            w = line.split()
            if len(w) > 1 and w[0] in ("some", "full") and w[1].startswith("avg10="):
                x = float(w[1][6:])
                if 0 <= x <= 100:
                    out["pressure_" + w[0] + "_avg10_percent"] = x
except (OSError, ValueError):
    pass
tops = []
nested = []
budget = 0
charge = 0
serial = 0


def scan(path, parent=None):
    global budget, charge, serial
    try:
        with os.scandir(path) as files:
            for e in files:
                budget += 1
                if budget > 2048 or time.monotonic() - start > 0.2:
                    out["truncated"] = True
                    return
                if not e.is_dir(follow_symlinks=False):
                    continue
                b = value(e.path + "/memory.swap.current")
                if b is None:
                    out["unavailable_entries"] += 1
                    continue
                if parent is None:
                    charge += b
                if not b:
                    continue
                serial += 1
                category = {
                    "user.slice": "user_workloads",
                    "system.slice": "system_services",
                    "machine.slice": "machines",
                    "init.scope": "system_init",
                }.get(e.name)
                if category is None:
                    category = {
                        "service": "service",
                        "scope": "scope",
                        "slice": "slice",
                    }.get(e.name.rsplit(".", 1)[-1], "other")
                r = dict(
                    snapshot_id=serial,
                    parent_snapshot_id=parent,
                    category=category,
                    charged_swap_bytes=b,
                )
                if parent is None:
                    tops.append((r, e.path))
                else:
                    nested.append(r)
    except OSError:
        out["unavailable_entries"] += 1


scan(root)
tops.sort(key=lambda r: -r[0]["charged_swap_bytes"])
for row, path in tops[:24]:
    if out["truncated"]:
        break
    scan(path, row["snapshot_id"])
nested.sort(key=lambda r: -r["charged_swap_bytes"])
out["omitted_rows"] = max(0, len(tops) - 24) + max(0, len(nested) - 48)
out["top_level"] = [row for row, path in tops[:24]]
out["nested_non_additive"] = nested[:48]
out["charged_to_readable_top_level_bytes"] = charge
if "swap_used_bytes" in out and charge <= out["swap_used_bytes"]:
    out["not_attributed_to_sampled_top_level_bytes"] = out["swap_used_bytes"] - charge
out["non_atomic_counters_mismatch"] = (
    "swap_used_bytes" in out and charge > out["swap_used_bytes"]
)
if (
    out["truncated"]
    or out["unavailable_entries"]
    or out["omitted_rows"]
    or out["non_atomic_counters_mismatch"]
    or "swap_used_bytes" not in out
):
    out["status"] = "partial"
out["snapshot_epoch_s"] = int(time.time())
out["collection_ms"] = int((time.monotonic() - start) * 1000)
print(json.dumps(out))
