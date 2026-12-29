---
title: Android Toast Dismiss Deduplication, /btw Tab Parity, and Overlay Drawer Traps
category: logic-errors
module: android/app/src/main/kotlin/io/github/segfawlt/gravityzilla/app/ui/
tags: [android, compose, toast, btw, concurrency, parity, accessibility, drawers]
problem_type: logic-error
date: 2026-12-29
---

# Android Toast Dismiss Deduplication, /btw Tab Parity, and Overlay Drawer Traps

## Problem

Non-ephemeral hub warning toasts (such as `"Reopened fresh ACP session (saved state diverged)"`) stayed pinned forever on Android, the inline `/btw` dock bar permanently consumed mobile height, and delayed HTTP `btwAction` responses could overwrite newer SSE `/btw` deltas.

## Symptoms

- Actionless `ToastSeverity.WARNING` cards had no close button on Android and persisted across hub restarts (`toast_engine.rs` restores unresolved non-ephemeral records).
- Any existing `/btw` tab kept a bottom dock card open above the composer and expanding it stacked two text inputs vertically.
- A delayed `BtwActionResponse` could revert streamed assistant text, flip `working` back to `true`, or undo concurrent tab switches.
- First hub-created `/btw` tab (`index = 2`) rendered as `"Tab 3"` on Android while `agy-tui` showed `"2"`.
- Tapping empty space inside an overlay drawer fell through to the sibling `clickable` scrim and closed the drawer.

## What Didn't Work

Rendering all `activeToasts` unconditionally risked duplicating or accidentally dismissing dialog- and elicitation-backed toasts. Calling `replicaStore.updateBtwTabs(...)` unconditionally after HTTP `btwAction` raced against concurrent SSE `BtwUpdated` and `BtwDelta` frames.

## Solution

- Add `ReplicaStore.resolveToastLocal(toastId)` and a `48dp` dismiss button (`action_id: "dismiss"`) on `ToastDockCard`; filter out `toast.resolved`, `pendingDialogs`/`pendingElicitations` `toastId`s, `dialogRequestId` actions, and `"dialog:"`/`"elicit:"` `dedupeKey`s in `OpenCodeScreenProjector` (plus `!it.resolved` on `applyBootstrap` and `ToastEvent.Snapshot`).
- Track a monotonic `btwStateVersion` in `ReplicaStore` (bumped on bootstrap, hydration, `BtwUpdated`, and `BtwDelta`) and gate HTTP write-backs with `updateBtwTabsIfUnchanged(...)`; add an in-flight guard per session in `submitBtwPrompt()` and only clear `btwDrafts[sid]` when it still equals the submitted draft.
- Move `/btw` into a full-height right-side overlay drawer (`SideQuestionDrawerContent`) triggered by a header toggle button (with `openCodeTapTarget()` and merged `semantics { contentDescription; role = Role.Button }`) or a mid-screen right-to-left swipe honoring a `28dp` right-edge exclusion zone for Android system Back.
- Add a no-op `.clickable(interactionSource = ..., indication = null) {}` pointer absorber on the shared `RightDrawerOverlay`, call `focusManager.clearFocus()` on drawer transitions, and display `"Tab ${tab.index}"` to match `agy-tui`.

## Why This Works

Hub warning toasts have no expiry and rely on `POST /v1/toasts/{id}/action` with a non-action ID (`"dismiss"`) to mark them resolved globally. Gating HTTP write-backs with a local mutation version ensures SSE deltas remain authoritative, while the pointer absorber prevents Compose from dispatching unhandled drawer-panel taps to the backdrop scrim.

## Prevention

Keep regression tests in `ReplicaStoreTest` (2-item `[A, B]` local toast resolution and stale `updateBtwTabsIfUnchanged` rejection), `OpenCodeProjectionTest` (`resolved`, `dialog:`, `elicit:`, and `index = 2` parity), `ViewModelLifecycleTest` (409-suppressed dismiss, auto-create `/btw`, double-tap guard, draft preservation), and `DualDrawerGestureTest`.

## References

0
