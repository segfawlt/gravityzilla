---
title: Sync active_detail history fields on live SessionUpsert and bootstrap reconnect, and render center chat before right dock
category: logic-errors
module: crates/agy-tui/src/state/replica.rs
tags: [agy-tui, replica, sse, bootstrap, right-dock, history, render-order]
problem_type: logic-error
date: 2026-12-30
---

# Sync `active_detail` History Fields on Live `SessionUpsert` and Bootstrap Reconnect, and Render Center Chat Before Right Dock

## Problem

In `agy-tui`, `ReplicaStore::apply_envelope` handles `HubPayload::SessionUpsert` directly and `apply_bootstrap` handles same-epoch reconnects directly; neither calls `apply_detail_payload`. Adding `det.reverted_prompts` clearing and `det.compacted_through_msg_id` updates only inside `apply_detail_payload` only ran on buffered events replayed inside `finish_hydration`. Separately, rendering `render_right_dock` before `render_center_chat` left the right-dock `History` tab reading the previous frame's `chat_turn_spans` and viewport bounds.

## Symptoms

- Reverting turns and then sending a branching prompt or running `/compact` emitted `SessionUpsert` (`reverted_turn_count == 0`, new `compacted_through_msg_id`), yet `History` kept displaying stale `Rewound` rows, fake `↷ redo`, and the old compaction floor until session reload.
- Same-epoch SSE reconnect (`apply_bootstrap`) left `det.reverted_prompts` and `det.compacted_through_msg_id` stale after hub-side branch or compaction.
- Reading `hit_map.chat_turn_spans` inside `render_right_dock` lagged one frame behind chat scroll, wrapping, or `<details>` toggles.

## What Didn't Work

- Updating `det.reverted_prompts` and `det.compacted_through_msg_id` only inside `apply_detail_payload` missed live post-hydration `SessionUpsert` and reconnect `apply_bootstrap`.
- Preferring `detail.compacted_through_msg_id.or(summary.compacted_through_msg_id)` let a stale `detail` floor shadow a newer `summary` floor.

## Solution

1. Extract `sync_detail_history_from_summary(det, summary)` in `crates/agy-tui/src/state/replica.rs` and call it in all three paths: `apply_bootstrap`, `apply_envelope` (`SessionUpsert`), and `apply_detail_payload` (`SessionUpsert`).
2. In `history_dock.rs`, prefer `summary.and_then(|s| s.compacted_through_msg_id.as_ref()).or(detail.compacted_through_msg_id.as_ref())`.
3. In `crates/agy-tui/src/ui/mod.rs`, render `chat_pane::render_center_chat(...)` **before** `margin_dock::render_right_dock(...)` so `History` always reads same-frame `chat_turn_spans` and visible row bounds. (Their `Rect`s and `UiHitMap` fields are disjoint.)
4. Clear `history_pinned_msg_id` on revert/redo, session switches, `/new`, and every manual chat scroll action (`PageUp`/`PageDown`/`Ctrl+End`/wheel/scroll pill/`Ctrl+U`/`Ctrl+D`/`Ctrl+B`/`Ctrl+F`).

## Why This Works

Routing all three `SessionUpsert` / reconnect paths through one helper prevents live SSE and reconnect divergence from `finish_hydration`. Ordering `render_center_chat` ahead of `render_right_dock` removes the 1-frame highlight lag without adding a second layout pass.

## Prevention

- Whenever a new `SessionDetailEnvelope` field derives from or clears on `SessionSummaryLite` updates, add its sync to `sync_detail_history_from_summary` (or sibling helper) and verify all three callers: `apply_bootstrap`, `apply_envelope`, and `apply_detail_payload`.
- Test live post-hydration `SessionUpsert` and same-epoch `apply_bootstrap` explicitly in `app_tests.rs`.
- See also [agy-tui-sse-upsert-replay-and-snapshot-seq.md](./agy-tui-sse-upsert-replay-and-snapshot-seq.md).

## References

0
