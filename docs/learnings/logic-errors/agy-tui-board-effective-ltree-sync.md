---
title: Auto-LTree fallback on docked Session Board desyncs input from rendered mode
category: logic-errors
module: crates/agy-tui/src/ui/session_board.rs
tags: [agy-tui, session-board, ltree, visual-select, hit-map, responsive-layout]
problem_type: logic-error
date: 2027-01-02
---

# Auto-LTree Fallback on Docked Session Board Desyncs Input From Rendered Mode

## Problem

When the docked right Margin sidebar (`30..=38` cols) defaulted ON at `120+` columns, the Session Board frequently auto-fell back from Paired Columns to L-Tree on standard `120..=158`-col terminals with 5 active columns. The renderer used the computed `is_ltree` flag, while `crates/agy-tui/src/input/board.rs` read only `view.board_view_mode`.

## Symptoms

- On a `140x40` terminal with 5 active columns and default-ON docked Margin, cards rendered vertically in L-Tree order.
- Pressing `j` stayed stuck or jumped in Paired Columns order instead of moving down the visible L-Tree list.
- Pressing `v`, moving across two rows, and pressing `D` highlighted both items visually (`ltree_order`) while silently dropping one item from the command batch.

## What Didn't Work

Relying on `view.board_view_mode == BoardViewMode::LTree` fails whenever width constraints trigger an automatic fallback without changing the user's preferred mode.

## Solution

Record the rendered effective mode on `UiHitMap` (`board_effective_ltree`, cleared in `clear_board()`), set it in `render_session_board`, reset it on `Tab`, and route `resolve_cursor_id`, `current_selection_order`, and `h`/`j`/`k`/`l` through one `effective_ltree(app)` helper:

```rust
fn effective_ltree(app: &App) -> bool {
    !app.view.board_show_parked
        && (app.view.board_view_mode == BoardViewMode::LTree
            || app.view.hit_map.board_effective_ltree)
}
```

## Why This Works

Input handlers and visual range resolution now read the exact layout mode rendered on screen, while keeping `board_view_mode` intact when the terminal widens again.

## Prevention

Whenever a Ratatui view auto-switches layout modes based on available width, store the effective rendered mode in `UiHitMap` and use it in keyboard navigation and visual selection handlers. Test the width-triggered fallback end to end (`render` followed by key dispatch).

## References

0
