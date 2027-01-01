---
title: Keep agy-tui drag selection rows unclamped, jitter-guarded, and non-whitespace
category: logic-errors
module: crates/agy-tui/src/state/view.rs
tags: [agy-tui, drag-selection, mouse, copy, osc52, jitter, pane-resize]
problem_type: logic-error
date: 2027-01-02
---

# Keep agy-tui drag selection rows unclamped, jitter-guarded, and non-whitespace

## Problem

Single clicks in blank pane space below rendered content copied the pane's last text line via OSC 52. Bare `Down` -> `Up` clicks during SSE scrolling, whitespace-only drags, and vertical pane shrink while holding `Down` on a pane's bottom row could also synthesize fake copies or highlight empty rows.

## Symptoms

- Clicking empty space in short/draft chats, Margin Overview, History, `/btw`, or below Left Sidebar cards emitted `HubCommand::CopyOsc52` containing the last line of the pane.
- Clicking a cell while streamed SSE output appended lines shifted `pane_visible_start`, causing mouse-up to copy text without any pointer drag.
- Dragging across blank margins or empty separator lines highlighted empty rows and overwrote the clipboard with newlines or spaces.
- Holding `Down` on the bottom row while composer growth or status chips shrank the pane bypassed same-cell jitter suppression on the next `Drag` event.

## What Didn't Work

- Guarding mouse-up solely with `head_col != anchor_col || head_doc_row != anchor_doc_row` (`d69a0d5`) broke once `b790cef` moved selection to 0-based document rows and clamped only `head_doc_row` to `doc_len - 1`.
- Setting `has_dragged = true` unconditionally on `will_edge_scroll` or wheel scroll let no-op boundary scrolls arm `Up` extraction for subsequent SSE shifts.
- Checking `!selected.is_empty()` allowed whitespace-only multi-row selections (`"\n"`) to overwrite the clipboard.

## Solution

1. **Symmetric unclamped document rows (`state/view.rs`):** Add `anchor_row: u16` and `has_dragged: bool` to `PaneDragSelection`. Remove `.min(doc_len - 1)` from `update_drag_at`, set `has_dragged = true` only when `head_col != anchor_col || head_doc_row != anchor_doc_row`, and require `self.active && self.has_dragged` in `is_dragged()`.
2. **Jitter and scroll gating (`input/mouse.rs`):** In `Drag(Left)`, return early when `!has_dragged && !will_edge_scroll && clamped_col == anchor_col && clamped_row == anchor_row`, and let `update_drag_at` set `has_dragged`. In mid-drag `ScrollUp | ScrollDown`, set `has_dragged = true` only when `projected_pane_visible_start(pane)` changes. In `Up(Left)`, call `update_drag_at` and extract text only when `has_dragged` is true, and emit `CopyOsc52` only when `selected.chars().any(|c| !c.is_whitespace())`.
3. **Vertical pane-shrink cancellation (`reduce/action.rs`):** In `apply_frame_output`, when `live != old` and `!has_dragged`, set `drag_selection.active = false` if `anchor_row < live.y || anchor_row > max_row`.
4. **Content-bounded highlight (`ui/mod.rs`):** In `apply_drag_highlight`, resolve `pane_doc_lines` (falling back to `pane_lines`), return early when empty or whitespace-only, and cap `max_y` to `source.len().saturating_sub(vis_start).min(usize::from(rect.height))`.

## Why This Works

Press and release coordinates now live in identical unclamped document row space, so clicking any blank row `>= doc_len` keeps `head_doc_row == anchor_doc_row` (`!is_dragged()`). Because `has_dragged` flips only on real intra-pane pointer motion or an actual scroll-offset change, bare `Down` -> `Up` clicks, same-cell jitter, and no-op boundary scrolls remain inert across SSE appends. Cancelling un-moved presses whose `anchor_row` falls outside a vertically shrunk pane guarantees `clamped_row == anchor_row` cannot be broken by layout shifts, and non-whitespace checks prevent empty selections from highlighting or writing OSC 52.

## Prevention

- Keep `anchor_doc_row` and `head_doc_row` in the same unclamped coordinate space; never clamp one endpoint to `doc_len - 1` inside drag updates.
- Never assume `Drag` or `Scroll` moved state without comparing against the anchor or prior `projected_pane_visible_start`.
- Keep the regression suite in `crates/agy-tui/src/app_tests.rs` (`blank_area_clicks_and_jitter_never_highlight_or_copy_across_panes`, `whitespace_only_and_blank_separator_drags_never_highlight_or_copy`, `stationary_click_and_jitter_survive_sse_scroll_shift`, `drag_crossing_doc_end_highlights_only_content_and_copies_last_line`, and `pane_shrink_and_boundary_edge_jitter_never_copy`) and `state/view.rs` (`unclamped_rows_past_doc_len_do_not_synthesize_drag`).
- Check the related `PaneDragSelection` note in `crates/agy-tui/src/terminal_io.rs` — it is test-only and unused by `App`.

## References

0
