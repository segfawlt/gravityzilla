---
title: Terminal markdown wrapping, GFM escaped pipes in backticks, inline-code bg, and UTF-8 backslash skips
category: logic-errors
module: crates/agy-tui/src/markdown.rs
tags: [agy-tui, markdown, gfm-tables, backticks, utf8, theme-bg, drag-selection]
problem_type: logic-error
date: 2026-12-30
---

# Terminal Markdown Wrapping, GFM Escaped Pipes in Backticks, Inline-Code Background, and UTF-8 Backslash Skips

## Problem

Hand-rolled chat markdown rendering in `crates/agy-tui/src/markdown.rs` wrapped raw strings before parsing inline syntax, dropped GFM tables and links, clobbered inline-code pill backgrounds on canvas rows, and skipped backslash-escaped bytes without verifying ASCII boundaries.

## Symptoms

- `**bold**`, `*italic*`, `` `code` ``, and links spanning a line wrap left dangling literal delimiters and inverted styles on the next line.
- GFM table cells containing `` `x\|y` `` kept the literal backslash because `split_table_row` copied backtick spans verbatim before inline parsing.
- Copying `base.bg` unconditionally onto `th.inline_code_style()` replaced `modal_bg` with `canvas_bg` on normal assistant lines.
- Jumping `i += 2` after `b'\\'` inside `scan_link_at`, `parse_link_dest_and_end`, and `find_delim_close` could land mid-character on multi-byte UTF-8 input like `\é` and panic on later `&s[..i]` slicing.

## What Didn't Work

- Wrapping raw markdown with `wrap_words_by_width` and calling `parse_inline_md_v2` per visual line: any span split across two lines loses its matching closing delimiter.
- Treating backtick spans inside GFM pipe tables as completely raw: CommonMark leaves backslashes literal inside code spans, so the table-level `\|` unescape must run while splitting cells.

## Solution

1. Parse inline tokens first (`parse_inline_tokens` with depth cap `MAX_INLINE_DEPTH = 8` and `no_close`/`failed_bt_mask` guards), then wrap styled spans (`wrap_inline_markdown` / `wrap_inline_tokens`) while keeping `FormattedBlock` `plain` strings equal to rendered text with `.trim_end()`.
2. In `split_table_row`, replace `\\|` with `|` even inside matched backtick spans (`&trimmed[i..close + run].replace("\\|", "|")`).
3. In `style_for_inline_code`, overwrite `code_style.bg` with `base.bg` only when `!th.palette.no_bg`, `base.bg.is_some()`, and `base.bg != Some(canvas_bg)` so canvas inline code keeps `modal_bg` while user cards inherit `user_msg_bg`.
4. Guard byte-level backslash skips with `bytes[i + 1].is_ascii()` before advancing `i += 2` in `parse_link_dest_and_end`, `scan_link_at`, and `find_delim_close`.

## Why This Works

Parsing before wrapping preserves emphasis and code spans across line breaks and aligns drag-selection column indices with screen cells. Unescaping `\|` during table splitting matches GFM table precedence over inline code. Checking `is_ascii()` guarantees byte jumps never bisect multi-byte UTF-8 codepoints.

## Prevention

- Run `wrapped_inline_formatting_never_leaks_delimiters`, `nested_inline_markdown_escapes_br_and_code_bg`, `links_images_and_balanced_urls` (including `[a\é](https://ex.com/\é "t\é") **bold \é**`), and `gfm_tables_align_wrap_escape_and_fallback_narrow` in `crates/agy-tui/src/markdown.rs`.
- Keep `assert_plain_matches_spans` in every new markdown rendering test to verify exact drag-selection column parity and width bounds.

## References

0
