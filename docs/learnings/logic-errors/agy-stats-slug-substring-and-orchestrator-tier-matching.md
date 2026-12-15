---
title: Substring Effort Matching and Bare Orchestrator Slugs Misroute agy-stats Quota Weights
category: logic-errors
module: config/plugins/stats/bin/agy-stats
tags: [agy-stats, model-tiers, xhigh, orchestrator, substring-matching]
problem_type: logic-error
date: 2026-12-08
---

# Substring Effort Matching and Bare Orchestrator Slugs Misroute agy-stats Quota Weights

## Problem

`compute_quota_units()` and `normalize_model_display()` in `config/plugins/stats/bin/agy-stats` independently parse raw model slugs and display names using substring checks, causing three attribution bugs:

1. `MODEL_QUOTA_WEIGHTS` inverted the Gemini 4 tier ladder (`neon` weights exceeded `carbon`, whereas real pricing and capability rank `Hydrogen < Neon < Carbon`).
2. `xhigh` and `low` variants for Neon, Carbon, and Hydrogen were missing from `_MODEL_DISPLAY_EXACT`, `normalize_model_display()`, and `compute_quota_units()`, so `"high" in ml` matched `xhigh` and default branches collapsed `low` into `Medium`/`High`.
3. Passing the raw slug `"gemini-pro-orchestrator"` to `compute_quota_units()` hit `"orch_argon"` instead of `"orch_carbon"` because `"carbon"` is absent from the bare slug even though `_MODEL_DISPLAY_EXACT` maps it to `"Orchestrator (Carbon)"`.

## Symptoms

- `gemini-4-neon-xhigh` and `gemini-4-hydrogen-xhigh` displayed and billed as `High`, while `gemini-4-neon-low` billed as `High` and `gemini-4-carbon-low` billed as `Medium`.
- Per-model quota attribution ranked Neon higher than Carbon and underweighted bare `gemini-pro-orchestrator` sessions as Argon.

## What Didn't Work

Adding `"xhigh"` after `"high"` in substring branches still lets `"high" in ml` intercept `"xhigh"` first, and relying solely on `_MODEL_DISPLAY_EXACT` leaves `compute_quota_units()` broken whenever callers pass raw slugs directly.

## Solution

- Reorder `MODEL_QUOTA_WEIGHTS` to `Carbon > Neon > Hydrogen` and add `carbon_low`, `neon_xhigh`, `neon_low`, and `hydrogen_xhigh` entries.
- Check `"xhigh"` / `"extra high"` before `"high"` and add explicit `"low"` branches in both `compute_quota_units()` and `normalize_model_display()`, plus exact entries in `_MODEL_DISPLAY_EXACT`.
- Match `ml == "gemini-pro-orchestrator"` alongside `"carbon" in ml` inside `compute_quota_units()` so raw and display forms both resolve to `orch_carbon`.

## Why This Works

Checking more specific effort tokens (`"xhigh"`, `"extra high"`) before `"high"` prevents substring shadowing, and aligning `compute_quota_units()` with `_MODEL_DISPLAY_EXACT` eliminates drift between raw transcript slugs and normalized display labels.

## Prevention

Assert monotonic `compute_quota_units()` ordering across all family and effort combinations (`Hydrogen < Neon < Carbon`, `Low < Medium < High < XHigh`, and `Orchestrator Argon < Orchestrator Neon < Orchestrator Carbon` using both raw slugs and display labels) whenever model weights or slug parsers change.

## References

0
