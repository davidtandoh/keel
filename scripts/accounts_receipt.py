#!/usr/bin/env python3
"""Write a bounded, non-secret Keel accounts receipt from an interactive macOS Aqua session."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

STATE = Path.home() / ".local/state/keel/accounts/latest.json"
WINDOW_LABELS = {
    "five_hour": "5h",
    "seven_day": "7d",
    "weekly": "wk",
    "model:fable": "Fable",
    "seven_day_opus": "Opus",
    "model:opus": "Opus",
    "seven_day_sonnet": "Sonnet",
    "model:sonnet": "Sonnet",
    "sonnet": "Sonnet",
}
KEYCHAIN_MARKERS = (
    "keychain_access_denied",
    "keychain_unreachable",
    "keychain_prompt_required",
    "keychain_access_required",
)


def parse_profile(spec: str) -> tuple[str, str, str | None]:
    parts = spec.split(":", 2)
    if len(parts) != 3 or parts[1] not in ("claude", "codex") or not parts[0]:
        raise argparse.ArgumentTypeError(
            f"invalid profile spec {spec!r}; expected id:claude|codex:[~/dir]"
        )
    config_dir = parts[2] or None
    if config_dir is not None and not config_dir.startswith("~/"):
        raise argparse.ArgumentTypeError(
            f"config_dir must start with ~/ when set: {config_dir!r}"
        )
    return parts[0], parts[1], config_dir


def probe_one(command: str, harness: str, config_dir: str | None) -> dict[str, object]:
    env = os.environ.copy()
    # An inherited cache-age override could present old evidence as current.
    env.pop(re.sub(r"[^A-Za-z0-9]", "_", Path(command).name).upper() + "_MAX_AGE", None)
    key = "CLAUDE_CONFIG_DIR" if harness == "claude" else "CODEX_HOME"
    env.pop(key, None)
    if config_dir:
        env[key] = str(Path.home() / config_dir[2:])
    try:
        proc = subprocess.run(
            [command, "--provider", harness, "--json", "--no-credential-refresh"],
            capture_output=True,
            text=True,
            timeout=10,
            env=env,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return {"auth_state": "unavailable", "remaining_percent": None, "windows": []}
    try:
        report = json.loads(proc.stdout)
    except ValueError:
        return {"auth_state": "unavailable", "remaining_percent": None, "windows": []}
    rows = report.get("providers", []) if isinstance(report, dict) else []
    for row in rows if isinstance(rows, list) else []:
        if not isinstance(row, dict) or row.get("provider") != harness:
            continue
        pct: int | None = None
        wins: list[dict[str, object]] = []
        for w in row.get("windows") or []:
            if not isinstance(w, dict) or w.get("shareOf") is not None:
                continue
            val = w.get("percentRemaining")
            if val is None:
                used = w.get("percentUsed")
                if isinstance(used, (int, float)) and not isinstance(used, bool) and 0 <= used <= 100:
                    val = 100 - used
            if isinstance(val, (int, float)) and not isinstance(val, bool) and 0 <= val <= 100:
                iv = int(round(val))
                pct = iv if pct is None else min(pct, iv)
                label = WINDOW_LABELS.get(w.get("id", ""))
                if label is not None:
                    wins.append({"label": label, "remaining_percent": iv})
        state = row.get("state") if isinstance(row.get("state"), dict) else {}
        blob = json.dumps(row, ensure_ascii=True)[:65536]
        if any(marker in blob for marker in KEYCHAIN_MARKERS):
            return {"auth_state": "keychain_locked", "remaining_percent": pct, "windows": wins}
        if "expired_refreshable" in blob:
            return {"auth_state": "refresh_required", "remaining_percent": pct, "windows": wins}
        if state.get("stale") is True or row.get("stale") is True:
            return {"auth_state": "stale", "remaining_percent": pct, "windows": wins}
        status = state.get("status") or row.get("status")
        if status in ("fresh", "ok"):
            return {"auth_state": "signed_in", "remaining_percent": pct, "windows": wins}
        return {"auth_state": "sign_in_required", "remaining_percent": pct, "windows": wins}
    return {"auth_state": "unavailable", "remaining_percent": None, "windows": []}


def atomic_write(path: Path, payload: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    os.chmod(path.parent, 0o700)
    if path.is_symlink():
        raise OSError(f"refusing to overwrite symlink: {path}")
    fd, tmp_name = tempfile.mkstemp(dir=path.parent, prefix=".latest.", suffix=".tmp")
    tmp = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, sort_keys=True)
            handle.write("\n")
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
    finally:
        if tmp.exists():
            tmp.unlink(missing_ok=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--profile",
        action="append",
        type=parse_profile,
        required=True,
        help="Profile spec as id:claude|codex:[~/dir] (repeatable)",
    )
    parser.add_argument("--output", type=Path, default=STATE)
    parser.add_argument(
        "--quota-command",
        default=os.environ.get("KEEL_QUOTA_CMD", ""),
        help="Quota adapter executable name or path (default: $KEEL_QUOTA_CMD)",
    )
    args = parser.parse_args()
    if not args.quota_command:
        # Keep the last receipt; an unconfigured probe has no evidence to write.
        parser.error("no quota adapter: pass --quota-command or set KEEL_QUOTA_CMD")
    profiles = {
        pid: probe_one(args.quota_command, harness, config_dir)
        for pid, harness, config_dir in args.profile
    }
    payload: dict[str, object] = {
        "version": 1,
        "timestamp": int(time.time()),
        "host_hash": hashlib.sha256(os.uname().nodename.encode()).hexdigest()[:12],
        "profiles": profiles,
    }
    atomic_write(args.output, payload)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
