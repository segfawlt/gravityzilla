---
title: Guard streaming pumps and order .turns.json before .jsonl under SessionTranscript lock to stop reverted turn resurrection
category: logic-errors
module: crates/agy-hub/src/coordinator/pumps.rs
tags: [agy-hub, concurrency, lock-ordering, transcript, turns-json, revert, streaming]
problem_type: logic-error
date: 2026-12-30
---

# Guard Streaming Pumps and Order `.turns.json` Before `.jsonl` Under `SessionTranscript` Lock to Stop Reverted Turn Resurrection

## Problem

When `Alt+U` reverts a turn mid-stream or immediately after cancelling an active turn, delayed ACP/Gemini-Web stream events and asynchronous disk writes can race with the transcript rewrite.

## Symptoms

Reverted messages, partial assistant deltas, or stale tool calls can reappear in memory or on disk after restart, or `<id>.jsonl` can reflect a rewound transcript while `<id>.turns.json` still holds stale `reverted_turns` or `needs_backend_branch` state.

## What Didn't Work

Checking `is_prompt_still_active` only before awaiting `t_arc.lock().await` or spawning unawaited `save_turn_state_async` writes after releasing `t_guard` left race windows where a revert ran between the check and the lock acquisition, or where an older `save_turn_state_async` overwrote newer turn state on disk.

## Solution

1. **Hold `t_guard` across turn-state persistence and message appends:** Await `save_turn_state_async` and call `append_messages_locked` while still holding the `SessionTranscript` async mutex (`t_guard`), and always drop `t_guard` cleanly relative to the synchronous `meta_store` `RwLock` (never hold `meta_store` across `.await`).
2. **Re-check `is_prompt_still_active` after acquiring `t_guard`:** In ACP and Gemini-Web pump handlers (`TurnDelta`, `ToolCallUpsert`, `MessageAppended`, `TurnCompleted`), verify `ctx.is_prompt_still_active(&sid, &message_id)` while holding the transcript lock before folding or appending inactive partial updates.
3. **Write `<id>.turns.json` before `<id>.jsonl` in `rewrite_transcript_locked`:** Inside one `spawn_blocking` closure, atomically write (or remove when empty) `<id>.turns.json` first and `<id>.jsonl` second via `atomic_write_0600`. If writing turn metadata fails, the existing `.jsonl` file remains untouched.

## Why This Works

Serializing every transcript mutation, active-turn check, and disk write through `t_guard` eliminates out-of-order writes between revert/redo, branch flag clearing, and late stream deltas. Persisting metadata before `.jsonl` avoids leaving a rewritten transcript paired with missing redo/branch metadata on partial I/O failure.

## Prevention

Any new handler that modifies `SessionTranscript.messages`, `checkpoints`, `reverted_turns`, `needs_backend_branch`, or `acp_expected_user_turns` must persist through `save_turn_state_async`, `append_messages_locked`, or `rewrite_transcript_locked` while holding `t_guard`, and any streaming pump must re-check `is_prompt_still_active` before persisting.

See also [agy-hub-shadow-git-turn-snapshots.md](./agy-hub-shadow-git-turn-snapshots.md) and [agy-hub-acp-staged-revert-expected-user-turns.md](./agy-hub-acp-staged-revert-expected-user-turns.md).

## References

0
