---
title: "Inline backtick details mentions break parseDetailsBlocks tag balancing"
category: logic-errors
module: pi/extensions/_shared/details-parser.ts
tags: [pi-extensions, details-dropdown, markdown, parser, backticks, commonmark, margin]
problem_type: logic-error
date: 2026-12-22
last_updated: 2026-12-30
---

# Inline Backtick `<details>` Mentions Break `parseDetailsBlocks` Tag Balancing

## Problem

`pi/extensions/details-dropdown/` already collapses `<details>` blocks into clickable `▸ Tech proof (click)` dropdowns, yet 5 of 203 real assistant messages in `~/.pi/agent/sessions/` rendered raw `<details>...</details>` HTML tags on screen.

## Symptoms

- Any assistant message whose `<details>` body mentioned `` `<details>` `` inside inline backticks rendered the entire `<details>` block uncollapsed in Pi.
- Running `parseDetailsBlocks(text, { allowUnclosed: false })` returned `0` blocks even though the outer block opened and closed cleanly.

## What Didn't Work

- Skipping fenced code blocks (`` ``` ``) alone: inline CommonMark backtick spans inside bullet text still hit `DETAILS_TAG_RE`.
- Adding a regex strip for `<details>` inside `outcome.mjs` and `overview.mjs` without first ignoring inline backtick `<details>` / `</details>` mentions risks mis-bounding the stripped range.

## Solution

1. **Mask exact-length inline backtick code spans per line (`maskInlineCodeSpans` / `maskInlineCodeLine`):** In `pi/extensions/_shared/details-parser.ts`, replace matched inline backtick runs (exact CommonMark §6.1 backtick run length, advancing with `line.indexOf`) with equal-length spaces before matching `DETAILS_OPEN_LINE_RE` and `DETAILS_TAG_RE`. Unmatched stray backticks stay untouched, and equal-length spaces keep all `line.start` UTF-16 offsets exact for `markdown.slice(...)`.
2. **Cache top-level closed blocks only after a following newline:** In `parseDetailsBlocks`, advance `topClosedCount` and `lastTopClosedResumeOffset` only when `lines[lineIdx + 1]` exists, so a streaming chunk ending mid-inline-code (e.g. `` `</details> `` without closing tick or `\n`) cannot poison `closedPrefixCache`.
3. **Skip lines lacking `details`:** Guard with `if (!/details/i.test(trimmedLine)) continue;` before calling `maskInlineCodeSpans`.
4. **Use the same balanced inline-code mask in outcome strippers:** In `config/plugins/margin/lib/outcome.mjs` (`stripCodeBlocks`) and `pi/extensions/_shared/agy-brain/overview.mjs` (`stripCodeAndDetails`), mask inline code spans per line to locate real `<details>...</details>` ranges, then slice the original unmasked text around those ranges so unrelated inline code spans on the same line never bridge or delete real tags.

## Why This Works

Masking inline code spans prevents `` `<details>` `` from pushing a bogus unclosed frame onto the tag stack (which left the outer `<details>` unmatched after the real `</details>` popped the inner frame) while preserving original content and character offsets.

## Prevention

- In `pi/extensions/details-dropdown/tests/details-dropdown.test.mjs`, assert `parseDetailsBlocks` and `AssistantMessageComponent` handle inline `` `<details>` ``, `` `<details open>` ``, `` `</details>` ``, double-backtick `` `` `<details>` `` ``, unmatched stray backticks, and paragraph lines starting with `` `<details>` ``.
- In `config/plugins/margin/tests/margin.test.mjs` and `pi/extensions/_shared/tests/shared.test.mjs`, assert visible prose mentioning `` `<details>` `` above `**Next:**` followed by a `Tech proof` block mentioning `` `</details>` `` and `**Picks:** 1A` still classifies as `next_step`.
- The Rust port in `crates/agy-tui/src/widgets/details_parser.rs` repeated the omission until `mask_inline_code_spans` and the backtick fence info-string guard (`if first == b'\`' && trimmed[count..].contains('\`')`) were added with regression test `ignores_inline_backtick_details_and_single_line_triple_backticks`.

See also: [Margin Follow-Up Classification Requires Unclamped Next Text, Details Stripping, and Worker-Gated Pause Flags](./margin-followup-classification-and-pause-gating.md) and [Terminal Markdown Wrapping, GFM Escaped Pipes in Backticks, Inline-Code Background, and UTF-8 Backslash Skips](./agy-tui-markdown-wrap-table-pipes-and-utf8-escapes.md).

## References

1
