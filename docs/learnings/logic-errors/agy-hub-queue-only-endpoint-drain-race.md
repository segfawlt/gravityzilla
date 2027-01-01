---
title: Separate queue-only endpoints from revert_turn_op to stop drain-race turn cancels
category: logic-errors
module: crates/agy-hub/src/coordinator/turns.rs
tags: [agy-hub, agy-tui, queue, revert, drain-race, btw, concurrency]
problem_type: logic-error
date: 2027-01-01
---

# Separate queue-only endpoints from revert_turn_op to stop drain-race turn cancels

## Problem

`agy-tui` previously exposed only `Alt+U` (`POST /v1/sessions/{id}/revert`) to pop a queued prompt back into the composer, and `/btw` queues had no pop or drop action at all. Reusing `revert_turn_op` for queue edit/drop shortcuts creates a destructive race against `dispatch_next_queued`.

## Symptoms

- `revert_turn_op` checks `rt.queued_prompts.pop_back()`, and when `None` falls straight through to `cancel_turn_op` plus transcript and shadow-git snapshot rollback.
- If the active turn drains the last queued item between the user's keypress and RPC arrival, a queue pop silently cancels the running turn and reverts workspace files.
- On the client, `apply_turn_revert_response` called `composer_editor.set_text(text)` and overwrote `queued_attachments`, clobbering any draft the user had started typing.
- `Ctrl+C` checked only `composer_editor.is_empty()` before escalating to `CancelTurn`, leaving restored attachments stranded or cancelling the active turn when clearing a popped attachment-only prompt.

## What Didn't Work

Reusing `POST /v1/sessions/{id}/revert` for `Up` or Leader queue actions cannot preserve single-operation safety under concurrent turn drain without altering `Alt+U` semantics. Adding a client-side `queued_prompts.is_empty()` guard alone cannot close the TOCTOU window between client state and hub runtime state.

## Solution

- Added dedicated `POST /v1/sessions/{id}/queue` (`QueueActionRequest::{PopLast, DropLast, ClearAll}`) on both operator Unix and remote TCP routers, implemented in `queue_action_op` (`crates/agy-hub/src/coordinator/turns.rs`).
- `queue_action_op` acquires `meta_store.write()`, mutates only `rt.queued_prompts` and `entry.queued_prompts`, never touches `rt.active_turn`, `entry.phase`, transcripts, or git snapshots, and clears stale `entry.queued_prompts` display state if `rt.queued_prompts` is already empty before returning `"Queue is empty"`.
- Added `BtwActionRequest::{PopQueued, DropQueued, ClearQueued}` plus optional `popped_text` and `banner` fields on `BtwActionResponse` so `/btw` queue mutations never abort `btw_tasks` or clear `tab.working`.
- Added `apply_queue_action_response` and `apply_btw_action_response` in `crates/agy-tui/src/app.rs` to push undo snapshots, prepend popped text above non-empty drafts (cursor at end of popped text), and prepend restored attachments ahead of existing staged attachments.
- Updated `Ctrl+C` in `crates/agy-tui/src/input/keymap.rs` to clear `queued_attachments` alongside `composer_editor` (and clear non-empty `btw_editor` before closing fullscreen or unfocusing `/btw`) before escalating to `CancelTurn`.
- Kept `Up` popping strictly gated to `VimMode::Insert`, `is_empty()`, `history_idx.is_none()`, and non-empty queue, leaving `Alt+U` revert unchanged.

## Why This Works

Queue mutations and turn reverts have incompatible failure semantics on an empty queue: a queue action must be a benign no-op, whereas a revert cancels work and rewinds files. Isolating queue operations on their own endpoint eliminates the fallthrough atomically under the coordinator runtime lock, while `SessionUpsert` / `BtwUpdated` keeps every connected TUI replica synchronized.

## Prevention

- Never route queue edit, drop, or clear actions through `revert_turn_op` or `cancel_turn_op`.
- Keep regression tests in `crates/agy-hub/src/tests.rs` (`queue_action_pop_drop_clear_and_drain_race_safety`) and `crates/agy-tui/tests/live_hub_e2e.rs` (`queue_pop_and_drop_syncs_across_clients_without_cancelling_turn`) verifying empty-queue calls return `"Queue is empty"` while `phase == SessionPhase::Working` and `tab.working == true`.
- Keep `crates/agy-tui/src/app_tests.rs` (`queue_up_leader_slash_btw_merge_and_preview_chips`) asserting non-empty draft/attachment merge with undo preservation and `Ctrl+C` clearing restored attachments before `CancelTurn`.
- Related: [Staged ACP revert/redo](./agy-hub-acp-staged-revert-expected-user-turns.md) and [Switch-away reap and attachment drafts](./agy-hub-switch-away-reap-and-attachment-drafts.md).

## References

0
