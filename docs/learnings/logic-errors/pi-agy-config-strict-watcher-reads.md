---
title: "Strict pi-agy.json watcher reads prevent corrupt or mid-write resets to defaults"
category: logic-errors
module: pi/extensions/_shared/config.ts
tags: [pi-extensions, config, fs-watch, strict-parse, margin-overview, agy-helpers]
problem_type: logic-error
date: 2026-12-21
---

# Strict pi-agy.json watcher reads prevent corrupt or mid-write resets to defaults

## Problem

Wrapping `readPiAgyConfig(getAgentDir())` in `try/catch` inside `fs.watch` handlers (`margin-overview` and `agy-helpers`) failed to protect live panes from malformed or mid-write `pi-agy.json` and legacy `agy-autocompact.json` files.

## Symptoms

When `pi-agy.json` contained invalid JSON or a non-object value, `readPiAgyConfig()` returned normalized defaults instead of throwing. Both watchers silently applied those defaults across every open pane (`sidebarHidden: false`, `autoCompact: 300k/enabled`, `autoMode.lock: false`) and emitted spurious `autocompact:changed` and `acp:compact` events.

## What Didn't Work

- Guarding `readPiAgyConfig(getAgentDir())` with `try { ... } catch { return; }` at the call site: `readJsonObject()` in `pi/extensions/_shared/config.ts` already caught every read and parse exception and returned `null`, so the caller's `catch` never executed.

## Solution

Add `strict?: boolean` to `ReadPiAgyConfigOptions` and `readJsonObject(filePath, strict)` in `pi/extensions/_shared/config.ts`. When `strict` is `true`, throw on non-object JSON and on any error other than `ENOENT`, while still returning `null` on `ENOENT` so missing primary configs fall back cleanly to legacy files. Wire `strict` to both `primary` (`pi-agy.json`) and legacy `agy-autocompact.json` in `readPiAgyConfig()`, and pass `{ strict: true }` from `applyExternalConfigSync()` in `margin-overview/index.ts` and `agy-helpers/index.ts`.

Related watcher hardening for `catalog.json`: [Pi model picker live sync signature latching, staged effort preservation, and strict catalog reloads](./pi-model-picker-live-sync-echo-and-catalog-guards.md).

## Why This Works

Startup readers keep forgiving default recovery, while live file watchers receive a strict signal whenever a watched config file is corrupt or partially written and preserve current in-memory state instead of clobbering sibling windows.

## Prevention

Keep strict-mode assertions in `pi/extensions/_shared/tests/shared.test.mjs` verifying throws on corrupt/array `pi-agy.json` and corrupt legacy `agy-autocompact.json` plus `ENOENT` fallback, alongside corrupt-file preservation tests in `pi/extensions/margin-overview/tests/margin-overview.test.mjs` and `pi/extensions/agy-helpers/tests/agy-helpers.test.mjs`.

## References

0
