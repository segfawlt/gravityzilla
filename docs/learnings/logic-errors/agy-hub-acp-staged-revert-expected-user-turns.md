---
title: Staged ACP revert/redo, epoch-anchored [min, max] replay bounds, and durable fallback context forwarding
category: logic-errors
module: crates/agy-hub/src/coordinator/turns.rs
tags: [agy-hub, acp, revert, redo, branching, expected-user-turns, epoch, compact, session-load, fallback-context]
problem_type: design-decision
date: 2027-01-01
---

# Staged ACP Revert/Redo, Epoch-Anchored Replay Bounds, and Durable Fallback Context Forwarding

## Context

`agy acp` does not expose a native turn-truncation RPC, emits zero assistant chunks for `/compact`, and omits or drops cancelled/failed turns during `session/load`. `agy-hub` must support OpenCode-style `Alt+U` revert plus lossless `/redo` while avoiding false `"saved state diverged"` resets, reset loops, and silent context loss when reopening saved conversations.

## Guidance

- **Keep `acp_session_id` intact during staged reverts:** On `revert_turn_op`, pop the turn onto `reverted_turns`, set `needs_backend_branch = true`, and leave `acp_session_id` attached so `/redo` restores messages, files, and the original backend ACP session with zero loss.
- **Branch only when a new prompt is sent:** When `dispatch_next_queued` (or direct prompt send) runs while `!reverted_turns.is_empty() || needs_backend_branch` and the job is not `/compact`, clear `acp_session_id`, set `force_fresh_session = true`, pass `context_prefix = format_rewound_history_context(&t_guard.messages)`, and pass bounds `(0, 0)` for the fresh backend conversation.
- **Split `/compact` from the next replayed user turn:** In `handle_update`, split consecutive `user_message_chunk` events when the previous non-empty chunk matched `is_compact_prompt_text` and the next chunk is non-empty and does not start with whitespace. Keep multi-block prompts (such as `context://conversation-so-far` plus prompt text) and whitespace-prefixed `/compact <focus>` args merged into one turn without inserting extra newlines.
- **Validate `session/load` with epoch-anchored `[min, max]` turn bounds:** Persist `acp_epoch_msg_id: Option<String>` (plus `PENDING_ACP_EPOCH_SENTINEL` when an idle non-empty transcript opens a fresh session without an originating prompt) in `<id>.turns.json`. Compute `(min_turns, max_turns)` from `acp_epoch_msg_id..` using `SessionTranscript::turn_bounds_for_slice`, excluding `/compact`, empty steered turns, `ACP worker error:`, `[compact cancelled]`, and quota-pause notices from `min_turns` (and skipping `/compact` when setting `saw_any_real_activity`). Keep `acp_expected_user_turns` solely as a legacy fallback when `acp_epoch_msg_id` is `None`, and only subtract `1` for `allow_missing_failed_turn` when `min_expected_user_turns` is `None`.
- **Carry `originating_turn_msg_id` on `AcpSessionBound`:** Pass the originating assistant message ID in `AcpSessionInit` and emit it in `AcpSessionBound` instead of reading `rt.active_prompt_msg_id` outside `t_guard`. Prevent older binds from regressing a newer `acp_epoch_msg_id`, and only write `PENDING_ACP_EPOCH_SENTINEL` when `acp_epoch_msg_id` is `None`.
- **Persist `needs_fallback_context` until a non-compact turn succeeds:** When `can_load == true` and `session/load` fails or diverges, persist `needs_fallback_context = true` in `<id>.turns.json` (and include it in `PersistedTurnState::is_empty()`), inject `fallback_context_prefix` once on the next non-compact prompt, preserve it across `/compact`, `stopReason: "cancelled"`, restarts, and `-32099` retries (without re-loading a stale `existing_acp_session_id` or emitting duplicate warning toasts), and clear it only on `FallbackContextDelivered` (`!job.is_compact && phase == SessionPhase::Idle`), `load_saved_session_op`, or `clear_branch`. Leave `needs_fallback_context` false when `can_load == false`.

## Why This Matters

Exact equality checks on `MessageRole::User` counts broke whenever `/compact` or steered turns emitted zero assistant chunks during `session/load`, opening blank replacement backend chats without resetting the expected turn counter and triggering an endless reset loop that hid prior UI history from the model.

## When to Apply

Apply whenever bridging turn-level undo/redo, compaction, or session resume onto a stateful ACP backend that lacks server-side truncation or replays heterogeneous user/assistant event sequences.

## Examples

- `SessionTranscript::expected_acp_user_turn_bounds()` slices from `acp_epoch_msg_id` forward (returning `(0, 0)` for `PENDING_ACP_EPOCH_SENTINEL` or a reverted epoch message) and returns `(min, max)`.
- `load_saved_session_op` clears `needs_backend_branch`, `needs_fallback_context`, `acp_expected_user_turns`, and `acp_epoch_msg_id` when re-importing an ACP snapshot.

See also [agy-hub-shadow-git-turn-snapshots.md](./agy-hub-shadow-git-turn-snapshots.md) and [agy-hub-turn-state-lock-ordering-and-pump-guard.md](./agy-hub-turn-state-lock-ordering-and-pump-guard.md).

## References

0
