---
title: Handling agy usage --json Disabled Buckets, Multi-Window HUD, and Async Quota Refresh
category: integration-issues
module: crates/agy-core/src/quota.rs
tags: [agy-tui, agy-hub, quota, usage-json, disabled-buckets, timeout, localtime]
problem_type: integration-issue
date: 2026-12-26
---

# Handling `agy usage --json` Disabled Buckets, Multi-Window HUD, and Async Quota Refresh

## Problem

In the Rust `agy-tui` and `agy-hub` workspace, quota parsing omitted the upstream `disabled` flag on buckets, `render.rs` displayed `primary_remaining_pct()` (the lowest bucket across all windows) with a hardcoded `wk` label and compact single-unit reset timers, and the status clock rendered UTC `now_ms`. Meanwhile, `refresh_quota_from_cli()` spawned `agy usage --json` without a timeout or single-flight guard, and synchronous refresh calls risked exceeding the client's 5-second request timeout.

## Symptoms

- Gemini showed the 5-hour percentage (`79%`, `2h`) labeled as weekly instead of `5h 79% 2h41m` alongside `wk 85% 1d9h`.
- Disabled third-party 5-hour buckets (`"disabled": true, "remaining_fraction": 1`) parsed as `100%` remaining instead of `off`, and disabled buckets with `0.0` could falsely block active prompts.
- The usage footer clock displayed UTC time instead of local wall-clock fetch time.
- Blocking manual refresh requests against a 15-second CLI poll risked false 5-second timeouts in the TUI and froze the event loop.

## What Didn't Work

Picking a single minimum bucket per group cannot represent both active `5h` and `weekly` windows accurately, and dropping an entire group when one bucket lacks a finite `remaining_fraction` hides healthy sibling buckets. Returning `refresh_quota_from_cli()` synchronously inside `/v1/agy/command` conflicts with `HubClient`'s 5-second `REQUEST_TIMEOUT` whenever `agy usage --json` takes longer than 5 seconds.

## Solution

- Add `#[serde(default)] pub disabled: bool` to `QuotaBucket` and parse `RawBucket` per bucket with optional `remaining_fraction`; map disabled buckets to `remaining_pct: 0`, `reset_at_ms: None`, and `disabled: true`, and filter `!b.disabled` in `primary_remaining_pct()`.
- Render both `5h` and `wk` inline per group in `quota_hud_line()`, cascading `label`/`short_label` (`Gem`/`Cld`), `" · "`/`" "`, and full two-unit vs compact timers so standard 120-column docks (29 columns wide) keep `2h41m` and `1d9h`, while using `trunc_to_width(label, 3)` for UTF-8 safety and `modal.width - 4` inside padded modals.
- Replace UTC `format_hhmm(now_ms)` with `format_local_hhmm(epoch_ms)` via `libc::localtime_r`, preferring `quota.fetched_at_ms`.
- Guard `refresh_quota_from_cli()` with `QUOTA_CLI_TIMEOUT = 15s` (killing the process group on timeout), check `status.success()`, serialize runs with `quota_refresh_lock.try_lock()`, and spawn `AgyCommandRequest::RefreshQuota` asynchronously so the hub updates clients via `HubPayload::QuotaUpdated`.

Related Python polling notes: [Attributing pi agy acp Sessions and Polling agy usage --json](./agy-stats-acp-surface-and-usage-json-polling.md).

## Why This Works

Upstream `agy usage --json` reports `5h` and `weekly` windows independently and marks inapplicable windows with `disabled: true` regardless of `remaining_fraction`. Filtering disabled buckets at selection time preserves accurate `0%` enforcement without false blocks, localizing `fetched_at_ms` reflects actual fetch recency in the user's timezone, and spawning refreshes asynchronously keeps the TUI event loop responsive under slow CLI invocations.

## Prevention

Keep regression tests in `crates/agy-core/src/quota.rs` covering `disabled: true` with both `remaining_fraction: 1` and `0.0`, and in `crates/agy-tui/src/lib.rs` asserting both `5h` and `wk` windows, two-unit timers at 120 and 160 columns, compact fallback at 84 columns, and `off` rendering for disabled buckets. Never await slow CLI subprocesses inside `HubClient` request handlers bounded by 5-second timeouts.

## References

0
