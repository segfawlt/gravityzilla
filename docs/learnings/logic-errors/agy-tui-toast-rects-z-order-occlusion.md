---
title: Check toast_rects click occlusion ahead of leader, divider, and usage hitboxes
category: logic-errors
module: crates/agy-tui/src/input/mouse.rs
tags: [agy-tui, hit-map, toast-rects, copy-tooltip, z-order, occlusion, mouse]
problem_type: logic-error
date: 2026-12-31
---

# Check `toast_rects` Click Occlusion Ahead of Leader, Divider, and Usage Hitboxes

## Problem

In `crates/agy-tui/src/ui/mod.rs`, `render_copy_tooltip` renders last before `modals::render_modal`, so the selection-anchored `Copied` popup sits above panes, divider rules, pinned leader rails, and the Usage HUD. When a narrow dock (`pane_rects[2].width < box_w`) cannot hold the tooltip, `render_copy_tooltip` falls back to clamping inside full `area`. In `crates/agy-tui/src/input/mouse.rs`, however, `hit_map.toast_rects` ran after `leader_hitboxes`, `left_rule_rect`/`right_rule_rect`, and `usage_hud_rect`.

## Symptoms

- Clicking on a visible `Copied` tooltip drawn over a narrow dock border, pinned leader rail, or Usage HUD passed straight through and started a divider drag, fired a leader action, or opened the Usage modal.
- Earlier top-right copy toasts rarely hit this because they rendered inside `transcript_area` instead of full `area`.

## What Didn't Work

- Keeping `toast_rects` alongside `scroll_pill_rect` and `code_copy_hitboxes`: that only occluded pane-local controls, not screen-level controls above them in `handle_mouse_at_inner`.

## Solution

Move the `hit_map.toast_rects` check in `crates/agy-tui/src/input/mouse.rs` immediately after `if app.modal.is_open() { ... }` and ahead of `leader_hitboxes`, `rule_hit`, and `usage_hud_rect`:

```rust
if app
    .view
    .hit_map
    .toast_rects
    .iter()
    .any(|r| rect_contains(*r, col, row))
{
    return Vec::new();
}
```

At the same time, stop calling `hit_map.toast_rects.clear()` inside `render_toasts` (`ui/mod.rs`) so multiple overlays rendered in the same frame append to `toast_rects` instead of wiping earlier rects.

## Why This Works

Pointer dispatch precedence must mirror render z-order. Any floating overlay painted with `Clear` right beneath modals needs its occlusion check immediately below modal input handling so no lower layer intercepts clicks inside the popup.

## Prevention

- Match `handle_mouse_at_inner` branch order directly to `ui::render` paint order whenever adding a floating overlay.
- Keep the regression assertion in `selection_copy_tooltip_anchors_near_drag_coalesces_occludes_and_expires` (`crates/agy-tui/src/app_tests.rs`) that points `usage_hud_rect` and `right_rule_rect` at the tooltip rectangle and verifies clicks return empty commands without opening Usage or starting a divider drag.

## References

0
