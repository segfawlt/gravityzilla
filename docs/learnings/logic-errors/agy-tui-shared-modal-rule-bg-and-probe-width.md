---
title: Shared Margin summary renderer leaked canvas rule backgrounds and inflated probe width
category: logic-errors
module: crates/agy-tui/src/ui/margin_dock.rs
tags: [agy-tui, ratatui, modals, margin-peek, surface-bg, sizing]
problem_type: logic-error
date: 2026-12-30
---

# Shared Margin Summary Renderer Leaked Canvas Rule Backgrounds and Inflated Probe Width

## Problem

Reusing `build_margin_summary_lines` inside the Session Board's Margin Peek modal (`crates/agy-tui/src/ui/session_board.rs`) produced dark canvas-colored horizontal stripes across the grey modal surface, while sizing the modal from a hardcoded `68% x 70%` box left most of the popup empty.

## Symptoms

- Live `niri-computer-use` screenshots of Margin Peek on `1908×1068` Ghostty showed two black horizontal bands across the lighter modal background where `indent_rule` lines rendered.
- Passing `inner_width: 64` to a probe call of `build_margin_summary_lines` caused rule lines (`"─".repeat(inner_width - LABEL_COL)`) to dominate `max_content_w` and lock content-fitted modals to the maximum width even when telemetry was empty (`"No margin telemetry"`).

## What Didn't Work

Relying on `Paragraph::new(lines).style(th.modal_style())` does not override explicit `Style` values already attached to child `Span`s (`th.rule_style(false)`, `th.muted_style()`, or colored status spans without `.bg(modal_bg)`).

## Solution

Pass an explicit `MarginRenderOpts` struct (including `in_modal: bool` and `session_title: Option<&str>`) into `build_margin_summary_lines`:

- Select `th.modal_style()`, `th.modal_muted_style()`, and `th.modal_rule_style()` when `in_modal` is `true`, and attach `modal_bg` via `with_surface_bg` to colored spans when `!th.palette.no_bg`.
- When probing content width in `render_margin_peek_overlay`, exclude lines whose trimmed text consists solely of `'─'` before computing `max_content_w`, then re-render final lines at the clamped `inner_w`.
- Count visual rows with `wrap_display_width(&line_plain_text(line), inner_w.max(1), usize::MAX)` and render with `.scroll((scroll as u16, 0))` instead of `.skip(scroll)`.

## Why This Works

Explicitly binding every span style to the target surface (`modal_bg` vs `canvas_bg`) prevents child spans from punching canvas-colored holes through modal widgets. Filtering synthetic rule lines out of width probing lets sparse telemetry collapse to a tight box (`44×9` in a `160×45` PTY) while still filling internal dividers to the final modal width.

## Prevention

Pass an explicit `in_modal` surface flag into any renderer shared between canvas panes and rounded modals, skip synthetic divider lines during content-width probing, and assert divider cell `.bg == modal_bg` in `TestBackend` tests.

## References

0
