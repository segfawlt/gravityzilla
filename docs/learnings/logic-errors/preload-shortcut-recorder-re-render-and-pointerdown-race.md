---
title: Imperative Shortcut Recorder Traps Global Keys and Races Pointerdown With Click
category: logic-errors
module: desktop-patch/lib/model-shortcuts.mjs
tags: [keydown, pointerdown, settings-ui, cleanup, event-listeners, desktop-patch]
problem_type: logic-error
date: 2026-12-09
---

# Imperative Shortcut Recorder Traps Global Keys and Races `pointerdown` With `click`

## Problem

An inline shortcut recorder inside an imperatively re-rendered Settings card (`section.textContent = ''`) left a global capture-phase `window` `keydown` listener active after re-renders or DOM detachment, hijacking all application keyboard input, and caused a `pointerdown`-vs-`click` detachment race when clicking sibling controls.

## Symptoms

- Clicking **Reset defaults**, toggling a different shortcut pill, or navigating away from Settings without a window `blur` leaves `isRecording === true` and `onKey` calling `preventDefault()`/`stopPropagation()` on every keystroke.
- Calling `render()` inside a capture-phase `pointerdown` listener when another button inside the section is pressed destroys and replaces that button before its `click` event fires, causing **Reset defaults** or a second shortcut pill to ignore the click.

## What Didn't Work

- **Guarding `startRecording` with `if (isRecording) return;` and storing `cleanup` inside the click closure:** Clicking a second pill became a no-op, and `render()` wiped the active button from the DOM without invoking `cleanup`.
- **Re-rendering on every outside `pointerdown`:** Detaching sibling buttons during capture-phase `pointerdown` swallowed pending `click` events inside the Settings card.

## Solution

1. **Hoist a single `activeRecordingCleanup` handle (`desktop-patch/lib/model-shortcuts.mjs`):** Store the active recorder's teardown function at module scope and invoke `activeRecordingCleanup()` at the top of `startRecording()`, at the top of `render()`, and inside `scanSettings()` whenever `!doc.body?.contains?.(activeSettingsSection.section)`.
2. **Restore button text in-place inside `cleanup()`:** Save `prevLabel` before entering `"Press keys..."` and restore `btn.textContent = prevLabel` directly inside `cleanup()` without calling `render()`.
3. **Scope outside-click cancellation to outside the section:** Only cancel on capture-phase `pointerdown` when `!e.target?.closest?.('[data-agy-model-shortcuts-section="true"]')`, leaving clicks on **Reset defaults** or sibling pills intact so `render()` or `startRecording()` handles the transition cleanly.

## Why This Works

Separating listener teardown and label restoration (`cleanup()`) from full section reconstruction (`render()`) ensures DOM nodes under the cursor stay attached through `click` while guaranteeing no path—re-render, pill switch, outside click, or route unmount—can orphan a capture-phase `keydown` listener.

## Prevention

Keep `patch.test.mjs` regression coverage asserting that `Reset defaults`, `Escape`, `Backspace`, and Settings re-render while recording clear `data-recording` and release global `window` key interception.

## References

0
