---
title: MutationObserver Text Rebuild Loops and Collapsed Menu Item Resync Ordering
category: integration-issues
module: desktop-patch/lib/model-shortcuts.mjs
tags: [mutation-observer, raf, dom, model-selector, desktop-patch, model-search]
problem_type: bug-fix
date: 2026-12-09
---

# `MutationObserver` Text Rebuild Loops and Collapsed Menu Item Resync Ordering

## Problem

Injecting a standalone reasoning-effort pill beside `[data-testid="model-selector-trigger"]` and flattening Orchestrator's planner submenu inside `[data-testid="model-selector-panel"]` introduced two DOM synchronization bugs: an infinite 60 fps `MutationObserver` loop and stale `agy-model-picker-known` entries in `model-search.mjs`.

## Symptoms

- Unconditionally clearing and rebuilding the effort button's children inside `syncDom()` triggers `MutationObserver` every frame, re-scheduling `requestAnimationFrame(syncDom)` indefinitely at 60 fps.
- When `model-search.mjs` attaches before `model-shortcuts.mjs` flattens `[data-testid="model-selector-orchestrator"]`, `agy-model-picker-known` still records `"Orchestrator"` instead of the flattened `Orchestrator · <Model>` rows.
- If `"Orchestrator"` was already listed in `agy-model-picker-hidden`, `model-search.mjs`'s `getModelItems()` matched `[data-agy-model-user-hidden="true"]` before checking `display: none` and kept `"Orchestrator"` in known models even after collapsing it.

## What Didn't Work

- **Rebuilding button DOM unconditionally on every sync:** Calling `btn.textContent = ''` and `appendChild(...)` inside a `MutationObserver`-driven `syncDom()` always emits new `childList` mutations.
- **Dispatching only an `input` event on `.agy-model-search-input`:** `input` re-runs `filterItems()`, not `syncKnownModels()`, so Settings → Model Picker Visibility never learns about the flattened rows.

## Solution

1. **Diff state and isolate self-mutations (`desktop-patch/lib/model-shortcuts.mjs`):** Track `data-agy-effort-label` on the effort button and update the inner `[data-agy-effort-text="true"]` span only when the label changes. Wrap `syncDom()` with an `isSyncing` guard and ignore `MutationObserver` targets matching `[data-agy-effort-dropdown], [data-agy-effort-menu], [data-agy-shortcuts-toast], [data-agy-orch-flat-item]`.
2. **Order collapsed check ahead of hidden check (`desktop-patch/lib/model-search.mjs`):** In `getModelItems()`, return `false` for `el.closest('[data-agy-orch-collapsed="true"]')` before the `[data-agy-model-user-hidden="true"]` early-return branch.
3. **Explicit resync event:** Listen for `'agy-model-search:resync'` on `[data-testid="model-selector-panel"]` in `model-search.mjs` to run both `syncKnownModels(getModelItems(panel).map(getModelKey))` and `filterItems()`, and dispatch it from `flattenOrchestratorMenu()`.

Related menu scoping rules: [Antigravity Model Selector DOM Scoping and `side="top"` Layout Freeze](./antigravity-model-selector-dom-scoping-and-layout-freeze.md).

## Why This Works

Checking `data-agy-effort-label` makes repeated `syncDom()` passes pure no-ops when model and effort state have not changed, while `isSyncing` and selector filtering break self-triggered observer cycles. Checking `data-agy-orch-collapsed` before `data-agy-model-user-hidden` guarantees collapsed native rows drop out of `getModelItems()` cleanly so `'agy-model-search:resync'` caches only the flattened rows.

## Prevention

Keep the `patch.test.mjs` regression assertions verifying that calling `syncDom()` twice on an unchanged model preserves the exact `effortBtn.children[0]` element reference and that flattening updates `agy-model-picker-known` via `agy-model-search:resync`.

## References

0
