---
title: Android Pre-Hydration /btw Submission and Live-Detail Fallback After 404
category: logic-errors
module: android/app/src/main/kotlin/io/github/segfawlt/gravityzilla/app/AgyViewModel.kt
tags: [android, btw, hydration, concurrency, replica]
problem_type: logic-error
date: 2027-01-02
---

# Android Pre-Hydration /btw Submission and Live-Detail Fallback After 404

## Problem

Submitting a `/btw` prompt before session detail finished hydrating spawned duplicate `NewTab()` calls or silently dropped hydrated tab state while clearing the draft, and `404` recovery selected stale tab IDs when SSE updated `/btw` tabs mid-flight.

## Symptoms

- `ReplicaStore.updateBtwTabsIfUnchanged` returns `false` whenever `activeDetail == null` or `activeDetail.summary.id != sid`, and whenever `finishHydration` bumps `btwStateVersion++`.
- Calling `remote.getSession()` directly in `submitBtwPrompt()` while `hydrationJob` was running discarded tab updates and sent responses if hydration finished mid-request, yet cleared `btwDrafts`.
- During `recoverBtwPromptAfterNotFound()`, reading tab IDs from `fetched.envelope` after `updateBtwTabsIfUnchanged` returned `false` picked a closed tab instead of the newer SSE tab.

## What Didn't Work

Writing `fetched.envelope` directly into `updateBtwTabsIfUnchanged` without joining `hydrationJob` raced initial hydration. Resetting `detailDelayMs = 0L` in unit tests masked the race instead of verifying that `submitBtwPrompt()` waits for hydration.

## Solution

- In `submitBtwPrompt()`, when `detail == null`, join any in-flight `hydrationJob`, run a token-fenced `hydrateSessionInternal` if `activeDetail` for `sid` is still missing, and abort without calling `NewTab()` or clearing `btwDrafts` if hydration fails or switches sessions.
- Extract `createNewBtwTab` so tab creation checks connection fencing, updates `replicaStore` safely, and falls back to live `activeDetail` tab IDs.
- In `recoverBtwPromptAfterNotFound()`, select `recoveredTabId` from `replicaStore.current().activeDetail` (when matching `sid`) before falling back to `fetched.envelope`, and return `Pair(response, versionBeforeRetry)`.

## Why This Works

Waiting for `hydrationJob` lets `finishHydration` seed `activeDetail` and `btwStateVersion` once before `Prompt` executes. Preferring live `activeDetail` after a rejected `updateBtwTabsIfUnchanged` respects newer SSE `BtwUpdated` frames instead of regressing to a stale snapshot.

## Prevention

Keep `ViewModelLifecycleTest.submitBtwPromptBeforeHydrationHydratesExistingTabWithoutSpawningDuplicate` running with `detailDelayMs = 250L` and asserting both `tab.id == "btw-1"` and `tab.working == true`, plus `runBtwActionPromptRecoversFrom404StaleTabWithoutLosingDraft`. See also [Android Toast Dismiss Deduplication, /btw Tab Parity, and Overlay Drawer Traps](./android-toast-dedup-and-btw-drawer-parity.md).

## References

0
