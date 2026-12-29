---
title: Android Compose Animatable Drawer Velocity, Gesture Consumption, and Absorber Traps
category: logic-errors
module: android/app/src/main/kotlin/io/github/segfawlt/gravityzilla/app/ui/SessionDrawerContainer.kt
tags: [android, compose, drawers, animatable, velocity, gestures, talkback, focus]
problem_type: logic-error
date: 2026-12-29
---

# Android Compose Animatable Drawer Velocity, Gesture Consumption, and Absorber Traps

## Problem

Replacing instant `mutableFloatStateOf` drawer jumps with `Animatable` springs, `VelocityTracker` flings, and draw-phase `graphicsLayer` transforms in `SessionDrawerContainer.kt` introduced subtle gesture, velocity, resize, and accessibility bugs.

## Symptoms

- Dragging a drawer all the way to its clamped bound and releasing with high velocity left a stale velocity queued, which launched the next scrim or Back close with the reversed flick velocity.
- Batched pointer move events read stale `Animatable.value` before `scope.launch { snapTo(...) }` ran, dropping drag deltas and passing an outdated offset into `settleDrawerDrag`.
- An `onDragCancel` fired for an ignored right-edge system-back swipe or unrelated child gesture cancelled an in-flight drawer spring and dropped its momentum.
- Swiping left on a 2-item `CatchUpStack` (`[A, B]`) on phones leaked unconsumed drag events to the parent drawer handler, flinging the entire left sidebar closed instead of advancing to card `B`.
- Changing container width while a drawer was closed animated from `-oldWidth` to `-newWidth`, briefly setting `leftVisible = true` and flashing the drawer and scrim.
- Guarding `LaunchedEffect(drawerOpen, btwDrawerOpen)` with `if (drawerOpen || btwDrawerOpen)` stopped initial focus clearing, but skipped `focusManager.clearFocus()` when closing a drawer and left the soft keyboard open during the closing animation.
- Using a no-op `.clickable(indication = null) {}` as a drawer-panel tap absorber prevented tap pass-through but exposed an unlabeled phantom button node to TalkBack.

## What Didn't Work

Storing `Animatable` target velocity in a `FloatArray` and clearing it only inside `if (anim.targetValue != target)` left stale values whenever a drag hit the clamped bound before release. Reading `Animatable.value` directly inside `onHorizontalDrag` also failed to reflect synchronously accumulated drag deltas across frames.

## Solution

- Always read and clear `pendingVelocities[i]` unconditionally at the top of `LaunchedEffect` before early returns, and clear it on `onDragStart`, same-state `onDragEnd`, and `onDragCancel`.
- Seed a local `dragOffsetPx` once when `dragTarget` locks, update it synchronously through `stepDrawerDrag`, and pass it to both `snapTo(dragOffsetPx)` and `settleDrawerDrag(..., offsetPx = dragOffsetPx)`.
- Gate `onDragCancel` spring recovery on `dragTarget == DrawerDragTarget.LEFT` or `DrawerDragTarget.RIGHT`, leaving `NONE` and `IGNORE` cancels untouched.
- Call `change.consume()` inside `CatchUpStack`'s `onHorizontalDrag` so card swipes stay local on phones.
- Track `lastLeftWidthPx` and `lastRightWidthPx` and call `snapTo(target)` whenever container width changes.
- Track `wasAnyDrawerOpen` in `MainScaffold.kt` and call `focusManager.clearFocus()` whenever `anyOpen != wasAnyDrawerOpen` so both open and close transitions dismiss focus while skipping the initial closed composition.
- Replace no-op `.clickable {}` panel absorbers with `.pointerInput(Unit) { detectTapGestures {} }` and add explicit `onClickLabel` values to both scrim clickables.

## Why This Works

Compose `pointerInput` callbacks run synchronously per pointer event while `Animatable.snapTo` suspends onto the coroutine dispatcher. Keeping a local accumulator avoids losing intra-frame deltas. Consuming nested horizontal drags stops parent gesture detectors from interpreting card swipes as drawer closes, and `detectTapGestures {}` absorbs unhandled taps without adding clickable accessibility semantics.

## Prevention

Keep `DualDrawerGestureTest` covering distance-threshold and fling-velocity boundaries (`1559f` vs `1800f`). Whenever editing drawer or overlay gesture handlers, check nested horizontal draggables for `change.consume()` using a 2-item `[A, B]` input and verify live open, blank-space tap, and swipe-close flows on device. See also [Android Toast Dismiss Deduplication, /btw Tab Parity, and Overlay Drawer Traps](./android-toast-dedup-and-btw-drawer-parity.md).

## References

0
