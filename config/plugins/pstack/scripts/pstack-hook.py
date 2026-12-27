#!/usr/bin/env python3
"""Fast single-process PreInvocation entrypoint for the pstack plugin (~10ms)."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import sys
from pathlib import Path


def _resolve_agy_pstack() -> Path:
    script_real = Path(__file__).resolve()
    repo_bin = script_real.parents[4] / "bin" / "agy-pstack"
    if repo_bin.is_file():
        return repo_bin
    local_bin = Path.home() / ".local" / "bin" / "agy-pstack"
    return local_bin


def main() -> int:
    if os.environ.get("AGY_HOOK_INTERNAL") == "1":
        print("{}")
        return 0
    target = _resolve_agy_pstack()
    if not target.is_file():
        print("{}")
        return 0
    try:
        loader = importlib.machinery.SourceFileLoader("agy_pstack_mod", str(target))
        spec = importlib.util.spec_from_loader("agy_pstack_mod", loader)
        if spec is None:
            print("{}")
            return 0
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        out = mod.run_pre_invocation_hook(sys.stdin.read())
        sys.stdout.write(json.dumps(out) + "\n")
    except Exception:
        print("{}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
