---
title: Removing the .max(4) floor on code_body_w preserves narrow fence borders and pane_lines parity
category: logic-errors
module: crates/agy-tui/src/markdown.rs
tags: [agy-tui, markdown, code-fence, borders, pane-lines, width, clipping]
problem_type: logic-error
date: 2026-12-31
---

# Removing the `.max(4)` Floor on `code_body_w` Preserves Narrow Fence Borders and `pane_lines` Parity

## Problem

When fenced code blocks gained rounded borders (`╭─ ... [copy] ─╮`, `│ ... │`, `╰───╯`) with width tiers (`>= 14`, `10..14`, `4..10`, and `< 4`), `format_blocks_inner` in `crates/agy-tui/src/markdown.rs` still clamped `code_body_w` with `.max(4)`. That clamp made the `< 4` degenerate branch unreachable and let prefixed code blocks exceed `total_w` inside narrow panes.

## Symptoms

- Calling `format_markdown_blocks("```rs\nabcdef\n```", "", 3, &th)` emitted 4-column bordered rows instead of 3-column `"───"` / `"abc"` rows, failing `assert_plain_matches_spans` width bounds.
- In narrow center panes (`area.width = 6..=8`, `thought_prefix` width `3`), `hit_map.pane_lines[1]` recorded width `prefix_w + 4 > transcript_rect.width` while `Paragraph` clipped the terminal buffer to `transcript_rect.width`, breaking drag-selection column parity.
- Inside the `< 4` branch, `body_w.max(1)` would also emit 1-column code chunks even when `body_w == 0`.

## What Didn't Work

- Handling `body_w < 4` solely inside `emit_fence_block` without inspecting the caller: `format_blocks_inner` unconditionally hid widths `0..=3` behind `.max(4)`.

## Solution

1. Drop `.max(4)` in `format_blocks_inner` (`crates/agy-tui/src/markdown.rs`):
   ```rust
   let code_body_w = total_w.saturating_sub(spans_width(&code_prefix));
   emit_fence_block(&mut out, &code_prefix, &lang, &fence_lines, code_body_w, th);
   ```
2. Return early in `emit_fence_block`'s `< 4` branch when `body_w == 0`, and wrap chunks at `body_w` rather than `body_w.max(1)` so emitted rows never exceed available width.

## Why This Works

Width-tiered block formatters can only guarantee `spans_width <= total_w` and `pane_lines == buffer` parity when callers pass the true remaining column count without artificial minimum floors.

## Prevention

- Never apply `.max(N)` width floors before handing `body_w` to block formatters that already implement narrow fallback tiers.
- Keep `fenced_code_blocks_render_rounded_borders_across_widths_and_modes` in `crates/agy-tui/src/markdown.rs` covering `body_w = 32`, `12`, `6`, and `3` with `assert_plain_matches_spans`.

## References

0
