---
title: Generic flash Substring Hijack Misattributes Custom Models in agy-stats
category: logic-errors
module: config/plugins/stats/bin/agy-stats
tags: [agy-stats, model-normalization, substring-matching, custom-models]
problem_type: logic-error
date: 2026-12-10
---

# Generic flash Substring Hijack Misattributes Custom Models in agy-stats

## Problem

`normalize_model_display()` matched `"flash"` anywhere in a lowercased slug and mapped it unconditionally to `Gemini 3.8 Flash`, while unrecognized non-empty slugs returned `None`.

## Symptoms

- `custom-glm-5-3-flash` sessions (`320` CLI steps) were attributed to `Gemini 3.8 Flash (High)` in summaries, charts, and `--json` model tables.
- Returning `None` for other unfamiliar model IDs caused `_resolve_initial_model()` and trace attribution to fall back to `"Unknown"` instead of preserving the actual slug.

## Root Cause

A permissive `elif "flash" in ml:` branch lacked vendor/family gating, so any third-party or custom endpoint containing the word `flash` collided with Gemini Flash. Returning `None` treated unknown model IDs identically to `"inherit"` or empty strings.

## Solution

Scope Flash normalization strictly to Gemini/3.8 identifiers (`"flash_lite" in ml or ("flash" in ml and ("gemini" in ml or ml.startswith("flash") or "3.8" in ml))`), return `None` only for empty/placeholder values (`""`, `"inherit"`, `"none"`, `"null"`, `"unknown"`), and return the stripped raw slug `s` for unrecognized custom models.

## Why This Works

Vendor-neutral tokens such as `flash`, `mini`, or `pro` routinely appear in custom endpoints; gating short aliases by provider prefix prevents silent cross-vendor misattribution without dropping unknown models.

## Verification

Unit-tested `normalize_model_display("custom-glm-5-3-flash") == "custom-glm-5-3-flash"` and `normalize_model_display("inherit") is None`, and confirmed live `--json --all` reports `custom-glm-5-3-flash` with `320` steps.

## References

0
