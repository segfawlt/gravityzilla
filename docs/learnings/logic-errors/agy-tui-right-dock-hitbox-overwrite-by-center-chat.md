---
title: RightDock renders before CenterChat so direct hitbox assignment wipes /btw click targets
category: logic-errors
module: crates/agy-tui/src/ui/chat_pane.rs
tags: [agy-tui, hit-map, render-order, right-dock, btw, code-copy, details]
problem_type: logic-error
date: 2026-12-30
---

# RightDock Renders Before CenterChat So Direct Hitbox Assignment Wipes `/btw` Click Targets

## Problem

In `crates/agy-tui/src/ui/mod.rs`, `margin_dock::render_right_dock` runs before `chat_pane::render_center_chat` on each frame. When `/btw` gained clickable `[copy]` and `<details>` hitboxes inside `render_btw_body`, center-chat rendering still overwrote `hit_map.code_copy_hitboxes` and `hit_map.details_hitboxes` with `=` instead of appending.

## Symptoms

- Fullscreen `/btw` registered `[copy]` and `<details>` hitboxes cleanly because `render_center_chat` did not run on that branch.
- Docked `/btw` rendered the code header and `<details>` rows on screen, yet `app.view.hit_map.code_copy_hitboxes` missed every `/btw` copy button (`fullscreen=false missing btw copy hitbox`).

## What Didn't Work

- Checking viewport scrolling or `body_w` thresholds inside `render_btw_body`: the code block was visible and pushed valid hitboxes into `hit_map`, but `render_center_chat` replaced both vectors right afterward.

## Solution

Replace direct assignment in `crates/agy-tui/src/ui/chat_pane.rs` with `.extend(...)`:

```rust
hit_map.pane_rects[1] = transcript_rect;
hit_map.pane_lines[1] = plain_lines;
hit_map.code_copy_hitboxes.extend(copy_hitboxes);
hit_map.details_hitboxes.extend(details_hitboxes);
```

Because `crates/agy-tui/src/ui/mod.rs` initializes a fresh `UiHitMap::default()` at the start of every frame, every pane can safely append its own click regions without clearing earlier panes.

## Why This Works

Shared per-frame hitbox vectors accumulate regions across multiple independently rendered panes. Using `=` in any pane that runs after another pane silently discards earlier entries whenever both panes share the same hitbox list.

## Prevention

- Treat shared `UiHitMap` vectors as append-only inside pane renderers (`push` / `extend`), clearing them only once at frame start in `ui::render`.
- Keep both docked (`fullscreen = false`) and fullscreen (`fullscreen = true`) assertions in `btw_dock_and_fullscreen_render_markdown_beyond_64_lines_with_hitboxes` inside `crates/agy-tui/src/app_tests.rs`.

## References

0
