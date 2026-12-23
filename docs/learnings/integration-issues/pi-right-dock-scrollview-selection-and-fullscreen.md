---
title: Docked ScrollView Layout Delegation, Focus Ownership, and Fullscreen Sync in RightDock
category: integration-issues
module: pi/extensions/_shared/right-dock.ts
tags: [pi-tui, right-dock, scrollview, btw-chat, focus, layout-node, fullscreen, selection]
problem_type: integration-issue
date: 2026-12-22
---

# Docked ScrollView Layout Delegation, Focus Ownership, and Fullscreen Sync in RightDock

## Problem

Dragging across multiple lines in the docked `/btw` sidebar selected across the entire terminal width (including the left sidebar, main chat, and `"│ "` gutter) because `BtwSidebarComponent` rendered as a flat component instead of exposing a nested `ScrollView` layout node.

## Symptoms

- `TuiAltScreen.getActiveSelectionText()` fell back to full-width `this.previousScreen` rows whenever a drag began outside a `ScrollView`.
- Returning `focus: true` from nested layout child components (`topHeaderComp` or `BtwSidebarComponent.handleMouse`) moved TUI focus off `#rightHost` onto a component lacking `handleInput`, stranding keyboard input.
- Leaving `maxSize: 64` on `HStack` entry 2 capped fullscreen `rightBasis = width` at 64 columns.
- Opening a higher-priority right-dock tab (such as `alt-leader`) cleared `dock.#fullscreenPaneId` without updating `btw-chat`'s `state.fullscreen`, leaving `[100%]` out of sync.

## What Didn't Work

- Returning `undefined` unconditionally from `BtwSidebarComponent.handleMouse` when `fullHeight` is true broke existing standalone unit tests that call `comp.handleMouse(...)` directly without mounting inside `RightDock`.
- Checking `active.follow` inside `scrollToEndIfFollowing` snapped scrolled-up users back to the bottom on streaming deltas because `TuiAltScreen.routeWheel` updates `ScrollView.isFollowingEnd` directly without calling `#scrollBy`.

## Solution

- Expose `[LAYOUT_NODE]()` on `#rightHost` in `pi/extensions/_shared/right-dock.ts` (bumped to `DOCK_VERSION = 5`) only when the active pane implements `[LAYOUT_NODE]()`, wrapping it below `rightTabHeaderComp` in a `VStack`.
- Remove `maxSize: 64` from entry 2 of `RightDock.#buildSplitRoot()` (keeping the non-fullscreen cap in `#computeSideWidths`), hide center entry 1 while right fullscreen is active, and invoke `onFullscreenChange` whenever `#fullscreenPaneId` changes or clears.
- In `pi/extensions/btw-chat/render.ts`, isolate the `"│ "` border gutter in a 2-column `HStack` sibling next to `new ScrollView(transcriptLeaf, { follow: "end", primary: false, overscroll: "contain", scrollbar: "auto" })`.
- Track `#inLayoutTree = true` lazily inside `[LAYOUT_NODE]()` so `BtwSidebarComponent.handleMouse` returns `undefined` only when actually mounted in `RightDock`, and omit `focus: true` from `#handleHeaderMouse` so `onFocus()` routes focus to `#rightHost`.
- Read `this.#scrollView.isFollowingEnd` in `scrollToEndIfFollowing`, defer off-bottom thread restore via `queueMicrotask` after `layoutComponent` updates `contentHeight`, and apply `dockHandle.setFullscreen(Boolean(state.fullscreen))` inside `openBtw`'s `activate()` callback after async mount.

## Why This Works

`TuiAltScreen` clips selection highlight, clipboard extraction, and drag auto-scroll to `box.rect` whenever a mouse press lands inside a `ScrollView` box, while `primary: false` preserves main chat's `primaryScrollView` ownership. Keeping focus exclusively on `#rightHost` preserves `capturesViewportInput`, focus border styling, and global extension shortcut forwarding.

## Prevention

- Never return `focus: true` without `focusTarget` from children inside a `RightDock` layout tree; call `onFocus()` so focus stays on `#rightHost`.
- Always test docked `ScrollView` drag selection inside a real `TuiAltScreen` layout frame (asserting copied text excludes left sidebar, main chat, and `"│ "` gutter) and verify `primaryScrollView` stays on main chat.
- See also [Pi Docked Sidebars Swallow Global Extension Shortcuts Without Forwarding to CustomEditor](./pi-right-dock-extension-shortcut-forwarding.md), [Pi TuiAltScreen consumes focus escapes ahead of onTerminalInput and sidebars trap blur on click](./pi-tui-focus-escapes-and-dock-blur-release.md), and [RightDock far-right rail swap, equalCenterSplit, and fullscreen coexistence](./pi-right-dock-far-right-rail-swap-and-equal-split.md).

## References

1
