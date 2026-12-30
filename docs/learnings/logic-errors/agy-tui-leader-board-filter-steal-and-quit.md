---
title: Board Leader shortcuts hijacked by board_filter_open and unexpected q quit
category: logic-errors
module: crates/agy-tui/src/input/modals.rs
tags: [agy-tui, leader, session-board, input-precedence, focus, filter]
problem_type: logic-error
date: 2026-12-30
---

# Board Leader Shortcuts Hijacked by board_filter_open and Unexpected q Quit

## Problem

When `AppModal::Leader` delegated Session Board actions from `handle_leader_key` to `handle_board_key`, two input precedence bugs broke user expectations: an active inline `/filter` input swallowed leader shortcuts as literal filter text, and pressing `q` while the board leader popup was open quit the entire TUI even when `--board` was not used.

## Symptoms

- On the Session Board, pressing `/`, then `Alt+Space`, then `f` (or clicking `f Toggle [1ST]` in the popup) appended `'f'` to `board_filter_editor` instead of toggling `[1ST]`.
- On the Session Board opened from chat (`board_only == false`), pressing `Alt+Space` then `q` terminated `agy-tui` even though the popup subtitle advertised `"Press key to run · K Full map · Esc close"` and normal board mode does not exit the app on `q`.

## What Didn't Work

Simply returning early on `AppModal::Leader` and forwarding keys straight to `handle_board_key` failed because `keymap.rs` matches `km.leader_mode` (`Alt+Space`) before `fullscreen_board`, leaving `app.view.board_filter_open = true` when the leader modal closes.

## Solution

In `crates/agy-tui/src/input/modals.rs`, handle Board Leader dismissal first and clear inline filter input before forwarding action keys:

```rust
if app.view.fullscreen_board {
    app.modal = AppModal::None;
    if key.code == KeyCode::Esc || key.code == KeyCode::Char('q') {
        return Vec::new();
    }
    app.view.board_filter_open = false;
    // Dispatch toggle_session_board, fullscreen_btw, K, s, n, or handle_board_key.
}
```

`Esc` and `q` return without clearing `board_filter_open`, so cancelling the popup leaves an in-progress filter intact.

## Why This Works

`handle_board_key` (`crates/agy-tui/src/input/board.rs:364-367`) routes every key into `handle_filter_key` whenever `app.view.board_filter_open` is `true`. Clearing `board_filter_open` on non-dismissal leader actions restores command dispatch, and treating `q` as modal dismissal aligns the Board Leader popup with the Switcher, Model Picker, and Usage modals.

## Prevention

Whenever a modal or leader menu delegates into a pane handler that owns an inline text-input mode, explicitly exit that input mode on action dispatch (not on cancel) and verify popup-open-over-filter and `q`-dismissal flows in unit tests.

## References

0
