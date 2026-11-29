---
title: Weight Calibrator Key Mismatch and Missing Ratio Preload Break agy-stats Quota Alignment
category: logic-errors
module: config/plugins/stats/bin/agy-stats
tags: [agy-stats, quota, calibration, camelCase, cache]
problem_type: logic-error
date: 2026-11-30
---

# Weight Calibrator Key Mismatch and Missing Ratio Preload Break agy-stats Quota Alignment

## Problem

Three bugs kept `agy-stats` stuck on hardcoded initial estimates instead of converging on upstream `/usage` truth:

1. `flatten_quota_pools()` outputs camelCase `"remainingFraction"`, while `_update_weight_calibration()` read snake_case `gem5.get("remaining_fraction")`, returning `None` and exiting early on every run.
2. `_CALIBRATED_BURST_TO_WK_PCT` was never preloaded from `quota_cache.json` at module startup, and `load_raw_telemetry()` did not recompute request/daily percentages after fresh calibration ran.
3. `_update_quota_calibration()` required `d_fh >= 0.30` (30% burn in one 5-hour cycle) and lacked `66.7` in its snap table, while cached-path updates were never persisted back to `quota_cache.json`.

## Symptoms

- `~/.config/agy-stats/weight_scales.json` was never created (`"weight_scales": {}`), leaving Gemini 4 weights ~1.8x below upstream burn (`28.1%` local weekly vs `52.2%` server).
- `quota_cache.json` kept `"ratios": {}`, locking 5h percentage estimates to the hardcoded `25.0%` burst-to-weekly ratio even when upstream moved at `43.8%`–`66.7%`.

## What Didn't Work

Relying solely on `fetch_live_quota()` to populate `_CALIBRATED_BURST_TO_WK_PCT` happened too late because `load_raw_telemetry()` computed `daily_out` before `fetch_live_quota()` ran.

## Solution

- Read `gem5.get("remainingFraction")` (falling back to `"remaining_fraction"`) in `_update_weight_calibration()` and return whether the scale changed.
- Preload `calibration.ratios` from `quota_cache.json` at startup, persist cached-path ratio updates back to `quota_cache.json`, lower the ratio calibration gate to `d_fh >= 0.05` (`d_wk >= 0.015`, `fh_used_f <= 0.50` anchor) with `66.7` in the snap tuple, and recompute `all_requests` plus `daily` in `load_raw_telemetry()` whenever `burst_to_wk_pct` or `_WEIGHT_SCALES` changes.

## Why This Works

Fixing the field name activates bounded (`[0.25, 15.0]`, 50% damped) self-calibration once 5h burn reaches `>= 8%` and `>= 30m` elapsed, and recomputing after calibration keeps CLI and JSON reports synchronized on the same run.

## Prevention

Assert in unit checks that `_update_weight_calibration()` and `_update_quota_calibration()` consume `flatten_quota_pools()` camelCase keys (`remainingFraction`) and produce non-empty `ratios` / `scales` on synthetic deltas.

## References

0
