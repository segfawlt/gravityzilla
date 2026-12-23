---
title: "Ghostty Shift-click reporting through tmux requires DCS-wrapped XTSHIFTESCAPE without focus-out resets"
category: platform-issues
module: pi/extensions/session-mux/index.ts
tags: [ghostty, tmux, xtshiftescape, dcs-passthrough, mouse, shift-click, session-mux, pi-tui]
problem_type: platform-issue
date: 2026-12-22
---

# Ghostty Shift-Click Reporting Through Tmux Requires DCS-Wrapped XTSHIFTESCAPE Without Focus-Out Resets

## Problem

Pi's `TuiAltScreen` decodes SGR mouse bit `4` into `event.shift`, yet Shift+Left-Click never reaches `OpenedSessionsSidebar.handleMouse()` under Ghostty 1.4.0 inside tmux with default settings.

## Symptoms

- Ghostty consumes Shift+Left-Click for native text selection instead of forwarding `\x1b[<4;x;yM` to the application.
- Emitting raw `\x1b[>1s` (`XTSHIFTESCAPE`) inside a tmux pane is silently swallowed by tmux before reaching Ghostty.
- Resetting `\x1b[>0s` on `\x1b[O` focus-out, when parked, on `/reload`, or during fallback pane swaps disables Shift-click reporting for sibling visible Pi panes.

## What Didn't Work

- Relying on `TuiAltScreen` SGR parsing alone: Ghostty defaults to `mouse-shift-capture = false`, intercepting Shift-clicks unless the running application requests override via `XTSHIFTESCAPE`.
- Writing raw `\x1b[>1s` / `\x1b[>0s` to `tui.terminal.write` inside tmux: PTY testing confirmed tmux strips the raw sequence instead of forwarding it to the outer terminal.
- Sending `\x1b[>0s` whenever a pane loses focus (`\x1b[O`) or enters `_pi-mux`: the pane-level blur or park races with another visible Pi pane sharing the same Ghostty terminal state.

## Solution

1. Wrap `XTSHIFTESCAPE` (`\x1b[>1s` to enable, `\x1b[>0s` to reset) in tmux DCS passthrough (`\x1bPtmux;\x1b...\x1b\\`) when inside tmux, and send the raw sequence outside tmux (`formatShiftMouseCaptureSeq(enable, insideTmux)` in `pi/extensions/session-mux/sidebar.ts`).
2. Assert enable when the sidebar is mounted, visible, and unparked, and re-assert on `\x1b[I` focus-in and unpark transitions.
3. Send reset only when hiding the sidebar while unparked, or on non-reload, unparked `session_shutdown` when not handing off to a fallback Pi pane. Never emit reset on `\x1b[O`, while parked, on `reload`, or after swapping to another Pi pane.

## Why This Works

Ghostty's default `mouse-shift-capture = false` explicitly permits application override via `XTSHIFTESCAPE`. With tmux `allow-passthrough on`, `mouse on`, and `focus-events on`, DCS-wrapped `\x1b[>1s` reaches Ghostty and tmux forwards Shift-modified SGR mouse reports (`\x1b[<4;x;yM` and `\x1b[<4;x;ym`) straight into the pane, where `TuiAltScreen` sets `event.shift = true`. Suppressing resets on blur, park, reload, and pane handoff prevents sibling Pi panes from clobbering the shared terminal flag.

## Prevention

- Reuse `formatShiftMouseCaptureSeq(enable, insideTmux)` if any other Pi sidebar opts into Shift-modified mouse clicks.
- Keep unit, raw SGR `TuiAltScreen` byte-dispatch, and `XTSHIFTESCAPE` lifecycle assertions in `pi/extensions/session-mux/tests/session-mux.test.mjs` covering tmux DCS wrapping, hide/show toggling, `\x1b[O` non-reset, `\x1b[I` re-assert, parked suppression, reload non-reset, and unparked quit reset.
- Note the tradeoff: while a visible Pi sidebar requests `XTSHIFTESCAPE`, Ghostty disables Shift-drag cross-pane text selection unless the user sets `mouse-shift-capture = never` in Ghostty config.

## References

0
