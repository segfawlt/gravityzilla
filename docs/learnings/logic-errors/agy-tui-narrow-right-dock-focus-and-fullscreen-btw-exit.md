---
title: Gate RightDock toggles on rendered width and re-home focus when exiting fullscreen /btw
category: logic-errors
module: crates/agy-tui/src/reduce/action.rs
tags: [agy-tui, right-dock, btw-chat, focus, fullscreen, responsive-layout]
problem_type: logic-error
date: 2026-12-30
---

# Gate RightDock toggles on rendered width and re-home focus when exiting fullscreen /btw

## Problem

In `agy-tui`, `show_right_dock` stays `true` even when narrow terminals (`width < 80`) drop `slots.right` in `split_workspace_v6_with_widths`. Two focus bugs emerged once `Alt+B` and `/btw` started auto-focusing the `/btw` dock and opening `fullscreen_btw` below 80 columns.

## Symptoms

1. Opening and focusing `/btw` at 120 columns, shrinking the terminal to 70 columns, and pressing `Alt+B` closed `/btw` back to Overview (`RightDockMode::Margin`) instead of opening `fullscreen_btw` on the first press.
2. Opening `fullscreen_btw` at 70 columns and exiting via `Esc`, `q`, `Ctrl+C`, or `Alt+F` cleared `fullscreen_btw = false` while leaving `focus` on `FocusPane::RightDock`. Subsequent keystrokes silently entered the hidden `/btw` buffer while suppressing `Ctrl+L` and `Ctrl+D`, and the center composer cursor disappeared.

## What Didn't Work

Checking `app.view.show_right_dock && app.view.right_dock_mode == RightDockMode::Btw` inside `toggle_btw_dock` fails after a resize below 80 columns because the user preference flag never flips to `false` when layout drops the pane. Similarly, checking `hit_map.slot_right.is_some()` directly races with `Alt+.` toggle-then-move keypresses that run before the next render frame.

## Solution

1. Track the last rendered width in `UiHitMap.frame_width` (`crates/agy-tui/src/state/view.rs`, set in `crates/agy-tui/src/ui/mod.rs`) and compute effective visibility in `pane_is_visible(app, pane)` (`crates/agy-tui/src/reduce/action.rs`), combining preference flags, `leader_pinned && show_right_dock` suppression, and width breakpoints (`>= 106` left, `>= 80` right; `0` unconstrained before first render).
2. Gate `toggle_btw_dock` on `pane_is_visible(app, FocusPane::RightDock) && app.view.right_dock_mode == RightDockMode::Btw`.
3. Route `fullscreen_btw` exits (`Esc` Insert/Normal, `q`, `Ctrl+C`, and `toggle_fullscreen_btw` for `Alt+F` and `board_only`) through a single `exit_fullscreen_btw(app)` helper that clears `fullscreen_btw` and moves `focus` back to `FocusPane::CenterComposer` whenever `!pane_is_visible(app, FocusPane::RightDock)`.

## Why This Works

User toggle intent (`show_left_sidebar`, `show_right_dock`) and rendered visibility diverge under responsive breakpoints and leader-rail pinning. Evaluating `pane_is_visible` from live flags plus `frame_width` handles both immediate toggle-then-focus keypresses and post-resize state without mutating persisted layout flags, and `exit_fullscreen_btw` ensures focus never lands on an unrendered pane after leaving fullscreen.

## Prevention

Regression tests in `crates/agy-tui/src/app_tests.rs` (`alt_h_and_alt_l_move_focus_directionally_across_visible_panes` and `alt_b_and_slash_btw_auto_focus_and_toggle_semantics`) cover `120 -> 70` resize before `Alt+B`, `Esc`/`Ctrl+C`/`Alt+F` exits on 70 columns, `leader_pinned` suppression, and `Alt+,`/`Alt+.` immediate toggle-then-move without an intermediate render.

## References

0
