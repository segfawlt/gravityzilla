---
title: "Pi TuiAltScreen consumes focus escapes ahead of onTerminalInput and sidebars trap blur on click"
category: integration-issues
module: pi/extensions/_shared/right-dock.ts
tags: [pi-tui, right-dock, focus, stdin-buffer, alt-screen, session-mux, mux-blur]
problem_type: integration-issue
date: 2026-12-20
---

# Pi TuiAltScreen consumes focus escapes ahead of onTerminalInput and sidebars trap blur on click

## Problem

Extensions needed to detect terminal focus-out (`\x1b[O`) and focus-in (`\x1b[I`) to gate `unreadDone` checkmarks on unfocused second terminals and release docked sidebar focus / transient overlays when switching away from a tmux pane. In addition, clicking the center chat column, blank sidebar rows, or an unfocused opposite sidebar left focus trapped on `RightDock` hosts.

## Symptoms

- `ctx.ui.onTerminalInput` never received `\x1b[O` or `\x1b[I` in fullscreen Pi TUI mode, so an unfocused second terminal still looked actively viewed and missed `✓` checkmarks.
- Left-clicking non-focusing areas in `OpenedSessionsSidebar` or `MarginOverviewComponent` left focus stuck on whichever sidebar host was active, including when switching via mouse click instead of `Enter`.
- Opening or closing `Alt+S` while a sidebar was focused restored overlay `preFocus` back onto the sidebar host instead of `defaultEditor`, and `blurSessionUi` calling `getOrCreateRightDock(tui)` could wrap `layoutRoot` prematurely.

## What Didn't Work

- Relying only on `ctx.ui.onTerminalInput` for `\x1b[O`/`\x1b[I`: `TuiAltScreen` registers `handleViewportInput` before extension listeners and returns `{ consume: true }` on both sequences.
- Clearing `unreadDone` and setting `terminalFocused = true` on any non-`\x1b[O`/`\x1b[I` terminal input: Kitty key-release events, terminal cell-size replies, and SGR mouse motion/wheel/release events falsely marked unfocused terminals active.
- Putting focus release only on `RightDock`'s `HStack.handleMouse`: clicking a non-focusing sidebar or Margin row returned `{ handled: true, render: false }`, stopping dispatch before `stack.handleMouse` ran.

## Solution

- Attach the `\x1b[O`/`\x1b[I` listener directly to `tui.terminal.stdinBuffer` (`"data"` event), falling back to prepending a non-consuming listener on `tui.inputListeners`, while keeping the same handler in `ctx.ui.onTerminalInput` with filters for `isKeyRelease(data)`, cell-size CSI (`6;H;Wt`), and SGR motion/wheel/release sequences.
- Export `getExistingRightDock(tui)` for non-creating blur calls and `dock.unfocus()` with `#findDefaultEditor()` fallback; bump `DOCK_VERSION` to `3` so `/reload` evicts stale v2 docks.
- Release `RightDock` focus from `stack.handleMouse` on center-column left presses (returning `undefined` so selection still works) and from `#createHost(side).handleMouse` when a left press hits an unfocused opposite host without returning `focus: true`.
- Emit `mux:blur` on outgoing switches and confirmed inactive-pane blur (never on OS Alt-Tab `\x1b[O` when `vis.isActivelyViewed` is `true`) so `margin-overview` clears modals/focus, `model-effort` closes `Alt+P`, and `btw-chat` unfocuses while staying visible.

## Why This Works

Reading `\x1b[O`/`\x1b[I` from `stdinBuffer` observes focus transitions before `TuiAltScreen.handleViewportInput` consumes them, and gating `mux:blur` by `getTmuxPaneVisibilityAsync()` separates OS window Alt-Tab from real tmux pane switches. Handling left-click blur at both `stack.handleMouse` and `#createHost.handleMouse` guarantees prompt focus recovery without breaking mouse selection or opposite-panel clicks.

## Prevention

- Never assume `ctx.ui.onTerminalInput` sees sequences consumed by `TuiAltScreen.handleViewportInput`; inspect `node_modules/@earendil-works/pi-tui/dist/tui-alt-screen.js` first.
- Use `getExistingRightDock(tui)` for teardown or blur paths, and filter Kitty/SGR release noise before treating terminal input as user focus.
- Related: [Pi Docked Sidebars Swallow Global Extension Shortcuts Without Forwarding to CustomEditor](./pi-right-dock-extension-shortcut-forwarding.md).

## References

0
