---
title: Inherited NODE_TEST_CONTEXT Causes node --test to Silently Skip Files and Exit 0
category: platform-issues
module: pi/scripts/run-extension-tests.mjs
tags: [node-test, testing, env, silent-skip]
problem_type: tooling-gotcha
date: 2026-12-22
---

# Inherited NODE_TEST_CONTEXT Causes node --test to Silently Skip Files and Exit 0

## Problem

Running `node --test <file>` or `node pi/scripts/run-extension-tests.mjs` inside a shell that inherits `NODE_TEST_CONTEXT` skips running the test files and exits `0`.

## Symptoms

`node --test` prints only:

```text
Warning: node:test run() is being called recursively within a test file. skipping running files.
```

Exit code stays `0`, masking real test failures.

## What Didn't Work

Relying on exit code `0` or running `node --test` directly without checking the test count (`ℹ tests N`).

## Solution

Prefix test commands with `unset NODE_TEST_CONTEXT &&` when executing `node --test` or `pi/scripts/run-extension-tests.mjs` in shells that may inherit `NODE_TEST_CONTEXT`, and confirm output prints non-zero `ℹ tests` / `ℹ pass` counts.

## Why This Works

Node's built-in test runner checks `process.env.NODE_TEST_CONTEXT` to prevent recursive spawning when invoked from inside another test process. When that variable leaks into a parent shell, every child `node --test` invocation treats itself as nested and skips file execution while succeeding.

## Prevention

Always check `ℹ tests` and `ℹ fail` counts in `node --test` output and clear `NODE_TEST_CONTEXT` before running standalone or scripted extension test suites.

## References

0
