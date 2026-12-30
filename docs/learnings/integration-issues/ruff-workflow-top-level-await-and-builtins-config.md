---
title: Antigravity Workflow Python Checks Need PyCF_ALLOW_TOP_LEVEL_AWAIT and Top-Level Ruff builtins
category: integration-issues
module: bin/agy-diagnostics
tags: [diagnostics, python, ruff, run-workflow, top-level-await, builtins, f704, f821]
problem_type: integration-issue
date: 2026-12-30
---

# Antigravity Workflow Python Checks Need PyCF_ALLOW_TOP_LEVEL_AWAIT and Top-Level Ruff builtins

## Problem

Antigravity `run_workflow` scripts (`workflow.py` or `scratch/*.py` using workflow primitives) allow top-level `await` and inject runtime globals such as `agent`, `parallel`, `phase`, `log`, `CONVERSATION_ID`, and `args`. Standard Python `compile()` and `ruff check --select=E9,F63,F7,F82` reject valid workflow scripts as syntax or undefined-name errors.

## Symptoms

- Python `compile(raw_bytes, path, "exec")` raises `SyntaxError: 'await' outside function` on valid `workflow.py` files.
- Ruff reports `F704` (`await statement outside of a function`) and `F821` (`Undefined name 'phase'`, `'parallel'`, `'agent'`, etc.).
- Passing `--config 'lint.builtins=[...]'` to `ruff check` fails with exit code `2` (`unknown field 'builtins'`) because Ruff CLI `--config` accepts top-level keys only, not `lint.`-prefixed keys.

## What Didn't Work

Using `--config 'lint.builtins=[...]'` in Ruff failed immediately with exit code `2` and listed `builtins` outside the allowed `[lint]` section keys.

## Solution

Detect workflow scripts via `is_antigravity_workflow_py()` (sibling `workflow.json`, `"scratch"` path containing `workflow.py` or workflow primitives, or `workflow.py` using both workflow primitives and top-level `await`), then:

- Call `compile(raw_bytes, str(path), "exec", flags=ast.PyCF_ALLOW_TOP_LEVEL_AWAIT)` when `is_workflow` is true (keeping flags `0` for ordinary `.py` files).
- Append `--ignore=F704` and `--config 'builtins = ["agent", "parallel", ...]'` (top-level TOML key, no `lint.` prefix) when invoking `ruff check --select=E9,F63,F7,F82`.

## Why This Works

`ast.PyCF_ALLOW_TOP_LEVEL_AWAIT` enables Python's native async-module parse mode while still catching real syntax errors, and Ruff's top-level `builtins` override suppresses `F821` only for Antigravity-injected globals while continuing to flag typos such as undefined variables inside workflow scripts. Ordinary `.py` files keep strict top-level `await` checking.

## Prevention

Keep `test_workflow_python_top_level_await_and_real_bugs` in `config/plugins/diagnostics/tests/test_diagnostics.py`, asserting that valid workflow `await` passes, typos still raise `F821`, syntax errors still raise `python-ast`, and non-workflow `service.py` still flags top-level `await`.

## References

0
