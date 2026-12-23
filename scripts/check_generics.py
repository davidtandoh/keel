#!/usr/bin/env python3
"""Reject new personal or legacy-tool literals in Keel source and tests.

Usage: python3 scripts/check_generics.py [--shrink]

The guard scans src/, ui-src/ and tests/ for personal home paths, private tailnet
names and ids, and legacy personal tool names. scripts/generics_allowlist.json
holds two kinds of exception:

- placeholders: invented fixture values, such as "example". The Rust public-tree
  scan reads the same lists.
- debt: existing legacy tool names, as file + token + allowed count + reason.
  A new file, a new token or a higher count fails. Paths and tailnets can never
  be recorded as debt.

After removing a legacy name, run with --shrink to lower the recorded counts.
--shrink never adds or raises an entry. If new debt is truly needed, edit the
JSON by hand and give the reason so that a reviewer sees it.
"""

import argparse
import json
import os
import re
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ALLOWLIST = Path(__file__).with_name("generics_allowlist.json")
SCANNED = ("src", "ui-src", "tests")
# Installed packages and generated output, as listed in the ignore files.
SKIPPED = {"node_modules", "test-results", "playwright-report", "__pycache__"}

HOME = re.compile(r"/(?:home|Users)/([A-Za-z0-9_-][A-Za-z0-9._-]*)")
TAILNET = re.compile(r"([a-z0-9-]+)\.ts\.net(?![a-z0-9-])", re.I)
TAILNET_ID = re.compile(r"(?<![a-z0-9])(tail(?=[a-f]*[0-9])[0-9a-f]{4,8})(?![a-z0-9])", re.I)
LEGACY = {
    "treehouse": re.compile(r"tree[-_]?house", re.I),
    "no-mistakes": re.compile(r"no[-_]?mistakes", re.I),
    "firstmate": re.compile(r"first[-_]?mate", re.I),
    "secondmate": re.compile(r"second[-_]?mate", re.I),
}


def load(path=ALLOWLIST):
    policy = json.loads(Path(path).read_text(encoding="utf-8"))
    seen = set()
    for entry in policy["debt"]:
        key = (entry["file"], entry["token"])
        if entry["token"] not in LEGACY or entry["count"] < 1 or not entry["reason"].strip():
            raise ValueError(f"invalid debt entry: {key}")
        if key in seen:
            raise ValueError(f"duplicate debt entry: {key}")
        seen.add(key)
    return policy


def files(root):
    for top in SCANNED:
        for folder, folders, names in os.walk(root / top):
            folders[:] = sorted(set(folders) - SKIPPED)
            for name in sorted(names):
                yield Path(folder, name)


def scan(root, policy):
    """Return (leaks, legacy counts by file and token)."""
    users = set(policy["placeholders"]["home_users"])
    tailnets = set(policy["placeholders"]["tailnets"])
    leaks, counts = [], Counter()
    for path in files(Path(root)):
        relative = path.relative_to(root).as_posix()
        # The file name occupies line 0, so names are checked like contents.
        text = relative + "\n" + path.read_text(encoding="utf-8", errors="replace")

        def report(rule, match):
            # Do not echo the value: the CI log may be public.
            line = text.count("\n", 0, match.start())
            leaks.append(f"{relative}:{line}: {rule}")

        for match in HOME.finditer(text):
            if match[1].rstrip("._-") not in users:
                report("personal home path; use /home/example", match)
        for match in TAILNET.finditer(text):
            if match[1].lower() not in tailnets:
                report("private tailnet name; use example.ts.net", match)
        for match in TAILNET_ID.finditer(text):
            if match[1].lower() not in tailnets:
                report("private tailnet id", match)
        for token, pattern in LEGACY.items():
            if found := len(pattern.findall(text)):
                counts[relative, token] = found
    return leaks, counts


def check(root, policy):
    """Return (errors, debt entries whose recorded count is now too high)."""
    errors, counts = scan(root, policy)
    allowed = {(entry["file"], entry["token"]): entry["count"] for entry in policy["debt"]}
    for (file, token), count in sorted(counts.items()):
        limit = allowed.get((file, token), 0)
        if count > limit:
            errors.append(f"{file}: {count} uses of legacy name '{token}', {limit} allowed")
    stale = [key for key, limit in allowed.items() if counts[key] < limit]
    return errors, stale


def shrink(root, policy):
    """Lower recorded counts to the current tree and drop cleared entries."""
    _, counts = scan(root, policy)
    kept = []
    for entry in policy["debt"]:
        count = min(entry["count"], counts[entry["file"], entry["token"]])
        if count:
            kept.append({**entry, "count": count})
    return {**policy, "debt": kept}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--shrink", action="store_true", help="lower recorded debt counts")
    args = parser.parse_args()
    policy = load()
    if args.shrink:
        policy = shrink(ROOT, policy)
        ALLOWLIST.write_text(json.dumps(policy, indent=2) + "\n", encoding="utf-8")
    errors, stale = check(ROOT, policy)
    for error in errors:
        print(f"FAIL {error}", file=sys.stderr)
    for file, token in stale:
        print(f"NOTE {file}: '{token}' debt shrank; run with --shrink", file=sys.stderr)
    if errors:
        print("See scripts/check_generics.py for the allowed exceptions.", file=sys.stderr)
        return 1
    total = sum(entry["count"] for entry in policy["debt"])
    print(f"PASS: Keel generics guard ({total} legacy names recorded as debt)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
