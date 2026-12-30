---
title: Sync Left Sidebar Cursor in select_viewed_session and Clear visual_select on Blur
category: logic-errors
module: crates/agy-tui/src/reduce/server.rs
tags: [agy-tui, focus, visual-select, sidebar, cursor, state-machine]
problem_type: logic-error
date: 2026-12-30
---

# Sync Left Sidebar Cursor in select_viewed_session and Clear visual_select on Blur

## Problem

When the left sessions sidebar switched to highlighting only the pointed-at card while focused (`LeftSessions`) and switching `viewed_session_id` live on movement, two subtle state-desync bugs appeared across shared state primitives:

1. `select_viewed_session` updated `viewed_session_id` without syncing `left_cursor_idx`, so switching sessions while `LeftSessions` stayed focused (via `SessionSwitcher`, `FocusSession`, fork creation, or archive fallback) highlighted the old row and left the newly viewed session unhighlighted.
2. `visual_select` is shared across `LeftSessions` and modals like `SessionSwitcher`, while `set_focus` did not clear it when leaving `LeftSessions` and `triage_sidebar.rs` omitted `left_focused` when computing `is_vis`. Leaving the sidebar with visual mode active leaked a second highlight onto the unfocused sidebar and silently suppressed live navigation upon returning.

## Symptoms

- Opening `SessionSwitcher` from `LeftSessions` and selecting another session moved chat content to session B while keeping the sidebar `▌` bar and highlight on session A.
- Activating `v` in `LeftSessions` and leaving focus (via `Alt+H`, `Ctrl+C`, `Alt+L`, or clicking another pane) left `selected_style()` painted on the visual range over the unfocused sidebar and blocked live `j`/`k` switching when refocusing later.

## What Didn't Work

- Syncing `left_cursor_idx` only in `cycle_session` and `focus_left_sidebar` missed modal/event callers of `select_viewed_session` (such as `SessionSwitcher`, server `FocusSession`, fork creation, and archive removal).
- Guarding only `show_active` on `!left_focused` in `triage_sidebar.rs` missed `is_vis`, allowing `is_cursor || is_vis` to override `show_active` while unfocused.

## Solution

- Sync `app.view.left_cursor_idx` inside `select_viewed_session` using `app.sidebar_sessions(now_ms).iter().position(...)`, removing the duplicate sync in `cycle_session`.
- Clear `app.view.visual_select` inside `set_focus` when leaving `FocusPane::LeftSessions`.
- Gate `is_vis` on `left_focused` in `render_triage_sidebar` (`!tombstoned && left_focused && vis_sel.contains(&idx)`).
- Render a muted reversed cursor marker (`is_tombstone_cursor`) when `left_focused` lands on a tombstoned row during the freeze window so focus remains visible.

## Why This Works

`select_viewed_session` is the single funnel for active-session transitions, so updating `left_cursor_idx` there keeps sidebar focus consistent across keyboard, switcher, cycling, and SSE callers. Clearing `visual_select` on blur and gating `is_vis` on `left_focused` prevents stale visual ranges from leaking across unfocused renders or hijacking subsequent `j`/`k` movement.

## Prevention

- Test `SessionSwitcher` selection while `FocusPane::LeftSessions` stays active (`app_tests.rs`).
- Test leaving `LeftSessions` clears `visual_select` (`app_tests.rs`).
- Test rendering the unfocused sidebar with non-empty `visual_select` highlights only `viewed_session_id` (`triage_sidebar.rs`).

## References

0
