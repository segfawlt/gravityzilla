---
title: Pi Custom Model Ordering Must Avoid Sorted Normalization, Field Drops, Pre-Group Sorting, and Empty-Selection Resets
category: logic-errors
module: pi/extensions/model-effort/helpers.ts
tags: [pi-extensions, model-effort, config, ordering, sorting, picker, state-machine]
problem_type: logic-error
date: 2026-12-20
---

# Pi Custom Model Ordering Must Avoid Sorted Normalization, Field Drops, Pre-Group Sorting, and Empty-Selection Resets

## Problem

Adding user-defined `modelOrder` and `providerOrder` arrays to `pi-agy.json` (`modelEffort`) exposed four subtle data-loss and ordering traps across `pi/extensions/_shared/config.ts`, `pi/extensions/model-effort/helpers.ts`, and `pi/extensions/model-effort/picker.ts`.

## Symptoms

- Reusing `normalizeStringList()` silently alphabetizes `modelOrder` and `providerOrder` on every read or write, undoing custom placement.
- Visibility toggles drop any field not explicitly copied by `writeVisibilityConfig()`, `setModelsVisibility()`, `setProvidersVisibility()`, and `toggleProviderVisibility()`.
- Sorting all models before `groupModelsByProvider()` promotes a non-`antigravity` provider with a custom `modelOrder` ahead of earlier non-`antigravity` providers when `providerMeta` is absent.
- Pressing `R` in Config `Models` mode when a filter leaves zero selected models passes `undefined` to `resetModelOrder(config, provider?)`, wiping `modelOrder` across every provider.

## What Didn't Work

- Treating `normalizeStringList()` as a generic deduplication helper fails because it ends with `.sort()`.
- Running `sortModelsForDisplay()` globally before `groupModelsByProvider()` relies on `firstSeen` bucket creation order, which shifts whenever custom-ordered models sort earlier.
- Using optional chaining (`cur?.provider`) when calling `resetModelOrder()` turns "nothing selected" into "reset all providers."

## Solution

1. Add a dedicated `normalizeOrderedStringList()` in `pi/extensions/_shared/config.ts` that trims and deduplicates first-seen entries without sorting, returning `undefined` when empty so default config shapes stay unchanged.
2. Centralize optional order-field propagation in `withOrderFields()` inside `pi/extensions/model-effort/helpers.ts` and spread it in all four writers/mutators (`writeVisibilityConfig`, `setModelsVisibility`, `setProvidersVisibility`, `toggleProviderVisibility`).
3. Group providers first, then sort each group's models in `getVisibleModels()` and `ModelEffortPicker.#resolveActiveModels()`:

```ts
return groupModelsByProvider(base, providerMeta, config).flatMap((g) => sortModelsForDisplay(g.models, config));
```

4. Guard `ModelEffortPicker.#resetOrder()` with `if (!cur) return;` before calling `resetModelOrder(this.#visibilityConfig, cur.provider)`.

## Why This Works

Custom ordering is per-provider for models and separate for provider groups. Keeping normalization order-preserving, propagating optional keys through one helper, grouping before per-group sorting, and requiring an explicit selected model before a scoped reset eliminates all four silent corruption paths.

## Prevention

- Keep regression assertions in `pi/extensions/_shared/tests/shared.test.mjs` proving `normalizeModelEffortSection` preserves insertion order, deduplicates first-seen, and omits empty keys.
- Keep regression assertions in `pi/extensions/model-effort/tests/model-effort.test.mjs` proving all visibility mutators preserve `modelOrder`/`providerOrder`, `getVisibleModels` without `providerMeta` keeps non-`antigravity` provider positions unchanged, and pressing `R` on an empty search filter leaves `modelOrder` intact.

## References

0
