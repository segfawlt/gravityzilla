---
title: Attributing pi agy acp Sessions and Polling agy usage --json
category: integration-issues
module: config/plugins/stats/bin/agy-stats
tags: [agy-stats, acp, pi, cli, usage-json, surface-attribution]
problem_type: integration-issue
date: 2026-12-10
---

# Attributing pi agy acp Sessions and Polling agy usage --json

## Problem

Headless `agy acp` sessions launched by `pi` write their transcripts and databases into `~/.gemini/antigravity-cli` alongside normal interactive CLI runs, making surface attribution indistinguishable by directory alone. At the same time, polling quota via `agy --print /usage --output-format json` invoked prompt handling instead of the native JSON usage subcommand.

## Symptoms

- All `35` non-empty `pi` ACP sessions existed in telemetry but were collapsed into `CLI`, giving zero visibility into `ACP` traffic vs interactive `CLI`.
- Live `/usage` polling incurred slower `--print` handling when `agy usage --json` was available directly.

## Root Cause

`pi-antigravity-acp` executes `agy acp` with the default CLI app-data root (`~/.gemini/antigravity-cli`), while `agy`'s ACP server writes dedicated `acp-server-*.log` files containing the spawned conversation UUIDs. Directory path inspection alone cannot separate `ACP` from `CLI`, and IDE/Desktop roots need extra root auto-discovery (`~/.gemini/antigravity*`, `AGY_STATS_DATA_DIRS`, `config["data_dirs"]`) plus `conversation_summaries.db` `source`/`app_data_dir` inspection.

## Solution

1. Scan `acp-server-*.log` across discovered Antigravity roots (`_collect_acp_cids()`) to identify all ACP conversation UUIDs and tag their surface as `"ACP"` ahead of directory heuristics (`CLI` / `IDE` / `Desktop`), reading `source` and `app_data_dir` from `conversation_summaries.db` as secondary signals.
2. Call `agy usage --json` first in `fetch_live_quota()` and retain `agy --print /usage --output-format json` only as a compatibility fallback, returning raw pool percentages, reset timestamps, and an explicit `expired` boolean without local quota-weight math.

## Why This Works

Correlating `acp-server-*.log` UUIDs cleanly isolates headless `pi` ACP runs inside shared `~/.gemini/antigravity-cli` storage without modifying the upstream `agy` runtime, while `agy usage --json` avoids prompt-turn overhead when querying server quota state.

## Verification

Verified against live telemetry (`35/35` non-empty `acp-server-*.log` transcripts tagged `surface == "ACP"`, `bySurface` showing `Desktop`, `CLI`, and `ACP`) and confirmed in Web UI Traces `ACP` filter via headless Chromium (`35` rows).

## References

0
