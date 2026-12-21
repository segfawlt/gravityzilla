---
title: "Pi model picker live sync signature latching, staged effort preservation, and strict catalog reloads"
category: logic-errors
module: pi/extensions/model-effort/index.ts
tags: [pi-extensions, model-effort, antigravity, fs-watch, catalog, concurrency, echo-loop]
problem_type: logic-error
date: 2026-12-20
---

# Pi model picker live sync signature latching, staged effort preservation, and strict catalog reloads

## Problem

Adding live cross-window file watching across `pi-agy.json`, `models.json`, `auth.json`, `settings.json`, and `antigravity/catalog.json` exposed four subtle state-corruption and dropped-sync bugs when events overlapped or transient reads failed.

## Symptoms

- Updating `models.json` and `settings.json` together while the picker was closed failed to find the new model and permanently latched its signature, dropping future syncs.
- Dropping `settingsChanged` while `localPersistCount > 0` or latching a post-hoc disk read silently swallowed concurrent sibling writes.
- Unrelated `reloadExternal()` calls overwrote the user's staged `h`/`l` effort selection on the active model.
- A transiently empty or corrupt `catalog.json` caused `readCatalog()` to return `emptyCatalog`, wiping learned Antigravity models and emitting `models:catalog-changed`.

## What Didn't Work

- Reading back `settings.json` after each local write to compute `lastPersistedDefaultSig`: a sibling write arriving during the flush was mistakenly latched as local output.
- Overwriting `#effortByModel` for `update.activeModel` whenever `update.activeEffort !== undefined` in `reloadExternal()`, even when neither active model nor effort changed.
- Subscribing `mux:blur` and `models:catalog-changed` only once at extension init: an in-process `session_shutdown` followed by `session_start` left both listeners dead.

## Solution

1. In `model-effort/index.ts`, track expected local values (`lastPersistedProvider`, `lastPersistedModelId`, `lastPersistedEffort`) inside `enqueuePersist`, set `pendingSettingsCheck` when `settings.json` changes during a local write, serialize `runAgentDirChange()` with a `while` loop, and refresh dirty `modelRegistry` before `syncBlankSessionFromDisk()` whenever `activePicker || settingsChanged`.
2. Latch `lastPersistedDefaultSig` in `syncBlankSessionFromDisk()` only after matching the model and applying (or confirming no diff), and wrap both external blank-session sync and `session_start` restore in `applyingExternalSync`. Assign `lastWrittenVisibilitySig` only after `writeVisibilityConfig()` succeeds, and re-attach `pi.events` listeners in `session_start`.
3. In `model-effort/picker.ts`, track `#lastActiveModelKey` and `#lastActiveEffort` so `reloadExternal()` overwrites the active model's effort only when the active model or effort actually changed, and prune removed keys from `#diskModelEfforts`.
4. In `pi/pi-antigravity-cli-acp/src/catalog.ts` and `antigravity.ts`, export `readCatalogStrict()` returning `undefined` on read/parse failure so `reloadCatalogFromDisk()` refuses to wipe learned models on corrupt or transient writes.

Related strict watcher parsing for `pi-agy.json`: [Strict pi-agy.json watcher reads prevent corrupt or mid-write resets to defaults](./pi-agy-config-strict-watcher-reads.md).

## Why This Works

Separating expected local writes from external disk changes eliminates both echo loops and dropped sibling updates. Refreshing `modelRegistry` before blank-session sync ensures newly added custom models resolve immediately, and strict catalog parsing ensures file-watcher reloads only accept valid JSON payloads.

## Prevention

Keep regression assertions in `pi/extensions/model-effort/tests/model-effort.test.mjs` verifying staged `h`/`l` effort preservation across unrelated `reloadExternal()` calls, closed-picker simultaneous `models.json` + `settings.json` sync, and non-empty window isolation, plus `pi/pi-antigravity-cli-acp/tests/index.test.ts` verifying `models:catalog-changed` emission, self-write suppression, and watcher shutdown cleanup.

## References

0
