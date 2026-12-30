---
title: Rust agy-tui SSE Tool Upserts, Multi-Step Thoughts, and Snapshot Hydration Dedup
category: logic-errors
module: crates/agy-tui/src/app.rs
tags: [agy-tui, agy-hub, sse, streaming, thinking-trace, replay-buffer, snapshot-seq]
problem_type: logic-error
date: 2026-12-26
---

# Rust `agy-tui` SSE Tool Upserts, Multi-Step Thoughts, and Snapshot Hydration Dedup

## Problem

Live streaming in `agy-tui` dropped tool-call updates and stalled on fast responses until the user clicked the session tab to reload `SessionDetail`. Multiple defects combined across `agy-hub` and `agy-tui`: duplicate-ID `MessageAppended` emissions were ignored, queued prompts skipped assistant placeholders, multi-step thoughts collapsed after early text, replay/broadcast buffers capped at 256 events, and unbatched single-envelope draws plus race-prone detail reloads risked lag and duplicate deltas.

## Symptoms

- Tool calls and tool output previews never appeared live during a turn, then suddenly rendered after clicking the session tab (`LoadSessionDetail`).
- Multi-step thinking traces collapsed back to step 1's first line as soon as the model emitted any preamble text before a tool call.
- Bursts exceeding 256 streamed deltas overflowed the hub replay buffer and forced `SnapshotRequired` resets, while rendering once per token stalled fast streams.
- Triggering `LoadSessionDetail` mid-stream could double-append `TurnDelta`s that were already present in the REST `SessionDetail` snapshot.

## What Didn't Work

Dropping duplicate `message.id` values inside `HubPayload::MessageAppended` assumed messages are immutable after insertion, which breaks `ToolCallUpsert` updates that re-emit `MessageAppended` with the same ID. Advancing global `app.last_seq` to a session detail snapshot's sequence number would silently drop unrelated events (`Toast`, `QuotaUpdated`, other sessions) with lower sequence numbers.

## Solution

- Upsert existing messages in place on `HubPayload::MessageAppended` (replacing `tool_calls` and `is_recovered`, and updating `text`/`thought` monotonically by length), emit assistant placeholder `MessageAppended` events in `dispatch_next_queued()`, and use `job.message_id` (`cmp-...`) in `send_prompt()` auto-compaction.
- Track `live_thinking_msg_id` on thought-only `TurnDelta`s (clearing on text deltas, session switches, or non-`Working` phase updates) so `render.rs` keeps active multi-step thoughts expanded even when earlier text exists.
- Raise `MAX_REPLAY_EVENTS` from `256` to `4096`, drain up to 512 ready `sse_rx` envelopes per draw frame through `coalesce_batch_commands()`, ignore stale `env.hub_epoch == self.hub_epoch && env.seq <= self.last_seq` (except `SnapshotRequired`), and advance `sse_cursor` only after `apply_envelope` on non-`SnapshotRequired` envelopes.
- Return `x-agy-snapshot-seq: {hub_epoch}:{seq}` on `GET /v1/sessions/{id}`, store it in `active_detail_snapshot_seq`, and skip only per-session `MessageAppended`/`TurnDelta`/`BtwUpdated` with `seq <= snapshot_seq`; clear `pending_detail_session_id` on `RequestBootstrap` failures, session removal/archive, and skipped stale `LoadSessionDetail` commands.

## Why This Works

In-place upserts match `agy-hub`'s `ToolCallUpsert` wire contract without inventing a new event type. Separating `active_detail_snapshot_seq` from global `last_seq` deduplicates overlapping REST and SSE transcript events without dropping unrelated hub payloads, and batching `sse_rx` drains eliminates per-token redraw backpressure.

## Prevention

Keep regression tests verifying: (1) placeholder `MessageAppended` -> thought delta -> preamble text -> same-ID `MessageAppended` tool call -> second-step thought delta renders live without calling `apply_session_detail`; (2) `dispatch_next_queued()` emits an assistant placeholder; (3) `sse_burst_over_1000_turn_deltas_delivers_in_order_without_lag` delivers 1,200 deltas with zero `SnapshotRequired`; and (4) `apply_session_detail_at` skips overlapping `TurnDelta`s while still applying non-transcript events.

Related: [ACP Partial tool_call_update Merge, Read-Body Suppression, and Full-File Diff Counts](../integration-issues/acp-partial-tool-call-update-merge-and-diff-stats.md).

## References

0
