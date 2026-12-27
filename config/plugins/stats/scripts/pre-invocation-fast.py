#!/usr/bin/env python3
"""Fast PreInvocation filter for agy-stats (~15ms vs ~147ms importing full CLI)."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys

USER_REQ_RE = re.compile(r"<USER_REQUEST>(.*?)</USER_REQUEST>", re.DOTALL)
STATS_CMD_RE = re.compile(r"/(?:stats(?::stats)?)(?:\s+(.*))?", re.IGNORECASE)


def main() -> int:
    if os.environ.get("AGY_HOOK_INTERNAL") == "1":
        print("{}")
        return 0

    raw_stdin = sys.stdin.read()
    try:
        payload = json.loads(raw_stdin) if raw_stdin.strip() else {}
    except Exception:
        print("{}")
        return 0

    if not isinstance(payload, dict):
        print("{}")
        return 0

    plugin_dir = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

    raw_in = str(payload.get("lastUserInput") or "")
    if raw_in.startswith('"') and raw_in.endswith('"'):
        try:
            raw_in = json.loads(raw_in)
        except Exception:
            pass
    m_req = USER_REQ_RE.search(raw_in)
    user_txt = (m_req.group(1) if m_req else raw_in).strip()
    is_stats_cmd = bool(user_txt and "\n" not in user_txt and STATS_CMD_RE.fullmatch(user_txt))

    if not is_stats_cmd:
        print("{}")
        return 0

    agy_stats = os.path.join(plugin_dir, "bin", "agy-stats")
    try:
        proc = subprocess.run(
            [sys.executable, agy_stats, "--pre-invocation-hook"],
            input=raw_stdin,
            text=True,
            capture_output=True,
            timeout=19,
        )
        if proc.returncode == 0 and proc.stdout:
            sys.stdout.write(proc.stdout)
        else:
            print("{}")
    except Exception:
        print("{}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
