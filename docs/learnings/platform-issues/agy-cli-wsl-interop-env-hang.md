---
title: Setting WSL_INTEROP=1 on Native Linux Causes agy CLI /usage Subprocess to Hang
category: platform-issues
module: config/plugins/stats/bin/agy-stats
tags: [agy, wsl, linux, subprocess, timeout, quota]
problem_type: platform-issue
date: 2026-11-30
---

# Setting WSL_INTEROP=1 on Native Linux Causes agy CLI /usage Subprocess to Hang

## Problem

`fetch_live_quota()` in `config/plugins/stats/bin/agy-stats` invoked `agy --print /usage --output-format json` with `env={**os.environ, "WSL_INTEROP": "1"}` and `timeout=6`.

## Symptoms

- On native Arch Linux (`7.3.6-zen1-1-zen`), running `agy --print /usage --output-format json` without `WSL_INTEROP=1` completes in `2.83s` (`rc=0`).
- Passing `WSL_INTEROP=1` causes the exact same `agy` invocation to hang past `8s` and `15s` until `subprocess.TimeoutExpired`.
- Because `fetch_live_quota()` silently catches exceptions and falls back to `quota_cache.json`, `agy-stats` stopped refreshing live `/usage` data without raising any visible error.

## What Didn't Work

Increasing the subprocess timeout alone still hit `TimeoutExpired` at `15s` as long as `WSL_INTEROP=1` remained in the child environment.

## Solution

Remove `env={**os.environ, "WSL_INTEROP": "1"}` from the `subprocess.run` call in `fetch_live_quota()` (and raise `timeout=10` as safety margin) so `agy` inherits the host environment cleanly.

## Why This Works

`agy` inspects `WSL_INTEROP` to enable Windows/WSL interop paths; forcing `WSL_INTEROP=1` on a non-WSL Linux host blocks inside WSL interop initialization instead of completing `/usage`.

## Prevention

Never inject `WSL_INTEROP` unconditionally into `agy` subprocess calls; inherit `os.environ` directly so WSL hosts keep their real `WSL_INTEROP` socket and native Linux hosts do not enter WSL code paths.

## References

0
