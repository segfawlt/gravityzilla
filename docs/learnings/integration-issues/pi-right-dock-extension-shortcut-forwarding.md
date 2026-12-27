---
title: Pi Docked Sidebars Swallow Global Extension Shortcuts Without Forwarding to CustomEditor
category: integration-issues
module: pi/extensions/_shared/right-dock.ts, pi/extensions/session-mux/index.ts
tags: [pi-tui, pi-extensions, right-dock, shortcuts, focus, custom-editor, session-mux, margin-overview]
problem_type: integration-issue
date: 2026-12-20
---

# Pi Docked Sidebars Swallow Global Extension Shortcuts Without Forwarding to CustomEditor

- **Date:** 2026-12-20
- **Category:** integration-issues
- **Tags:** `#pi-tui` `#pi-extensions` `#right-dock` `#shortcuts` `#focus` `#custom-editor` `#session-mux` `#margin-overview`
- **Status:** Verified

## Symptom

Focusing a docked sidebar (for example pressing `Alt+H` to focus the left opened-sessions column) trapped global extension shortcuts such as `Alt+L` (focus right margin), `Alt+P` (model picker), `Alt+S` (session switcher), and `Alt+N` (new session). Users had to press `Esc` or `Alt+H` again before switching focus or triggering any other global shortcut.

## Root Cause

Pi's interactive mode (`dist/modes/interactive/interactive-mode.js`) wires `pi.registerShortcut` handlers exclusively onto `this.defaultEditor.onExtensionShortcut` rather than a TUI-wide dispatcher. When `RightDock` moves focus from `defaultEditor` onto `#leftHost` or `#rightHost`, unhandled shortcuts never reach `defaultEditor.onExtensionShortcut`.

Additionally, `session-mux`'s `Alt+N` handler resolves the selected sidebar folder via `sidebarDockHandle?.isFocused()`, so unfocusing before reading the target directory loses the highlighted folder.

## Fix / Invariant

- In `pi/extensions/_shared/right-dock.ts`, `#findExtensionShortcutHandler()` checks `#previousFocus` first (O(1)) for an `onExtensionShortcut` function and falls back to a cycle-safe BFS (`visited` set) over `#originalRoot` (`children`, `readLayoutNode().component`, and `readLayoutNode().entries`).
- `#createHost(side).handleInput(data)` invokes `onExtensionShortcut(data)` before dispatching to the focused pane's `handleInput`, returning early when handled (`true`) so global shortcuts jump directly between sidebars without double-toggling local handlers while `#previousFocus` stays pinned to `defaultEditor` (so `Esc` returns straight to the editor).
- In `pi/extensions/session-mux/index.ts`, the `newSessionKey` shortcut reads `resolveNewSessionCwd(ctx)` before calling `sidebarDockHandle.unfocus()`.
- All three docked sidebars (`session-mux`, `margin-overview`, `btw-chat`) share `MIN_COLS = 60` (including the non-docked `btwOpen` footer fallback in `margin-overview/index.ts`), with `RightDock` 3-column trim floors set to `22`/`16`.
- **`createInteractiveTuiReference` Proxy pitfall on `/reload`:** Pi passes extensions a `Proxy({}, { get, set, has, getPrototypeOf })` with no `deleteProperty` trap (`dist/modes/interactive/tui-renderer.js`). Writing `tui[DOCK_SYM] = dock` sets the symbol on the underlying `renderer`, while `delete tui[DOCK_SYM]` hits the empty Proxy target `{}` and leaves the pre-`/reload` `RightDock` cached forever. Clear the reference via `store[DOCK_SYM] = undefined` (matching `store[DOCK_SYM] === this`) and guard `getOrCreateRightDock` with `existing.version === DOCK_VERSION && existing.disposed !== true` (unwrapping `existing.splitRoot`'s center entry when replacing an un-disposed stale dock).

## Verification

- `node --test pi/extensions/_shared/tests/shared.test.mjs` — confirmed RED before fix (`renderer[DOCK_SYM]` retained `RightDock {}` after `dispose()`), GREEN after fix (17/17 passed, including stale v1 dock eviction with `splitRoot` unwrap).
- `npm run check` — Biome and `tsc --noEmit` exited `0`.
- `node --test pi/extensions/_shared/tests/shared.test.mjs pi/extensions/margin-overview/tests/margin-overview.test.mjs` — all passed.

## References

0
