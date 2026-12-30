---
title: Multi-step ACP and /btw text chunks glue together across tool calls without blank-line separators
category: logic-errors
module: crates/agy-hub/src/providers/acp_worker.rs
tags: [agy-hub, acp, btw, streaming, markdown, tool-calls, newlines]
problem_type: logic-error
date: 2026-12-30
---

# Multi-Step ACP and `/btw` Text Chunks Glue Together Across Tool Calls Without Blank-Line Separators

## Problem

When an agent emitted prose, ran a tool call, and emitted another markdown block, both `acp_worker.rs` (`handle_update`) and `coordinator/turns.rs` (`spawn_live_btw_turn`) appended the new text chunk directly onto the previous text with no newline separator.

## Symptoms

- `"Checking."` followed by a `tool_call` and `"## Done"` rendered as `"Checking.## Done"`.
- Post-tool headings, lists, fences, and tables stopped being recognized as block-level markdown because they no longer started on a new line.

## What Didn't Work

- Unconditionally prepending `"\n\n"` after every tool call: this adds blank leading lines on tool-first turns and doubles spacing when the prior chunk already ended with `"\n\n"` or the next chunk already began with `"\n\n"`.

## Solution

Add shared helpers in `crates/agy-hub/src/providers/acp_worker.rs`:

- `count_trailing_nl(prev: u8, chunk: &str) -> u8` tracks consecutive trailing `\n` bytes clamped to `2` (accumulating across all-newline chunks).
- `step_separator_newlines(existing_trailing_nl: u8, incoming: &str) -> &'static str` returns `""`, `"\n"`, or `"\n\n"` so `existing_trailing_nl + sep.len() + incoming_leading_nl >= 2` (and `""` for empty incoming text).

Track turn-scoped `has_emitted_text_in_turn`, `saw_tool_since_text`, and `last_text_trailing_nl` atomics on `WorkerShared` (reset when `active_msg_id` is set and cleared). In `spawn_live_btw_turn` (`crates/agy-hub/src/coordinator/turns.rs`), track `(last_step, saw_tool)` per turn in a mutex and apply the same separator helper when `saw_tool` or `step_index` changes on a non-empty `msg.text`.

## Why This Works

Tracking both sides of the boundary guarantees every text block after a tool call or step transition starts cleanly on a new paragraph without corrupting tool-first turns or already-separated chunks.

## Prevention

- Keep `live_updates_insert_step_break_newlines_only_when_needed` in `crates/agy-hub/src/providers/acp_worker.rs` covering `text -> tool -> text`, pre-existing trailing/leading `\n\n`, single trailing `\n`, and tool-first turns.
- Apply the same `step_separator_newlines` helper when adding session-replay chunk assembly (such as `ReplayCapture` on newer branches).

## References

0
