---
title: pad_line_full_width unconditionally overwrites per-span background tints
category: logic-errors
module: crates/agy-tui/src/markdown.rs
tags: [agy-tui, ratatui, pad-line, span-bg, session-board, testing]
problem_type: logic-error
date: 2026-12-30
---

# pad_line_full_width Unconditionally Overwrites Per-Span Background Tints

## Problem

Tinted pill badges rendered inside full-width padded rows in `crates/agy-tui/src/ui/session_board.rs` lost their background tint on open-chat and selected cards. Both `render_board_card` and `render_ltree_body` built a `[1ST]` span styled with `tint_warning_bg`, yet the rendered terminal cell showed the row's `open_session_bg` instead.

## Symptoms

- `board_syncs_cursor_on_open_pads_cards_styles_1st_and_trims_ltree_tag` failed with `left: Rgb(20, 41, 31)` (`open_session_bg`) vs `right: Rgb(57, 48, 25)` (`tint_warning_bg`).
- In tests inspecting `TestBackend` cells, `row0.find("[1ST]")` also shifted two columns right because `"▌"` occupies 3 UTF-8 bytes but only 1 display column.

## What Didn't Work

Changing `pad_line_full_width` directly in `crates/agy-tui/src/markdown.rs` to preserve existing `span.style.bg` values was rejected because over 20 callers across modals, pickers, chat cards, and sidebars rely on `row_style.bg` overriding span backgrounds for active row highlights.

## Solution

Re-apply the badge style to the matching `[1ST]` span right after `pad_line_full_width` returns inside `crates/agy-tui/src/ui/session_board.rs`, leaving shared `pad_line_full_width` unchanged:

```rust
let (mut l1, _) = pad_line_full_width(Line::from(l1_spans), w, base_style, th.palette.no_bg, true);
if s.triage.heavy_next {
    restore_heavy_badge_style(&mut l1, base_style, th);
}
```

In `TestBackend` assertions, convert UTF-8 byte offsets returned by `.find(...)` to terminal columns with `UnicodeWidthStr::width(&row0[..byte_off])`.

## Why This Works

`pad_line_full_width` (`crates/agy-tui/src/markdown.rs:116-120`) unconditionally assigns `span.style = span.style.bg(bg)` whenever `!no_bg && row_style.bg.is_some()`. Restoring the pill style after padding keeps the badge background intact without altering selection highlighting in any other caller.

## Prevention

Whenever adding a background-tinted badge or pill inside a row passed to `pad_line_full_width`, restore its span style afterward and assert the cell's `.bg` in a `TestBackend` test indexed by display width rather than byte offset.

## References

0
