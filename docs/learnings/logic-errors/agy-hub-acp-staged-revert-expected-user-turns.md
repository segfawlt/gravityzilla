---
title: Staged ACP revert/redo keeps acp_session_id intact and tracks acp_expected_user_turns separately after branching
category: logic-errors
module: crates/agy-hub/src/coordinator/turns.rs
tags: [agy-hub, acp, revert, redo, branching, expected-user-turns, session-load]
problem_type: design-decision
date: 2026-12-30
---

# Staged ACP Revert/Redo Keeps `acp_session_id` Intact and Tracks `acp_expected_user_turns` Separately After Branching

## Context

`agy acp` does not expose a native turn-truncation RPC, yet `agy-tui` needs OpenCode-style `Alt+U` revert plus lossless `/redo` while also preventing `"saved state diverged"` resets when resuming a saved or post-branch session.

## Guidance

- **Keep `acp_session_id` intact during staged reverts:** On `revert_turn_op`, pop the turn onto `reverted_turns`, set `needs_backend_branch = true`, and leave `acp_session_id` attached so `/redo` restores messages, files, and the original backend ACP session with zero loss.
- **Branch only when a new prompt is sent:** When `dispatch_next_queued` (or direct prompt send) runs while `!reverted_turns.is_empty() || needs_backend_branch` and the job is not `/compact`, clear `acp_session_id`, set `force_fresh_session = true`, pass `context_prefix = format_rewound_history_context(&t_guard.messages)`, and set `expected_turns = 0` for the fresh backend conversation.
- **Track `acp_expected_user_turns` separately from transcript length:** After a branch starts a fresh ACP session, the hub transcript still holds earlier surviving user messages (for example, 3 user messages on disk while the new backend ACP session only holds 1). Record `acp_expected_user_turns: Option<usize>` in `<id>.turns.json` (initialized to `Some(1)` on the branching prompt and incremented on subsequent prompts) and compute `expected_acp_user_turns()` from that field instead of counting all `MessageRole::User` rows.
- **Clear branch flags only on a fresh non-reload bind:** Clear `needs_backend_branch` in `AcpSessionBound` only when `reloaded == false`, and clear both `needs_backend_branch` and `acp_expected_user_turns` when resetting/re-importing a full ACP snapshot in `load_saved_session_op`.

## Why This Matters

If the hub truncates or replaces `acp_session_id` immediately on `Alt+U`, `/redo` cannot resume the original backend conversation. Conversely, if a post-branch worker later respawns and checks total `MessageRole::User` count against `replayed_user_turns` from `session/load`, the mismatch triggers a false divergence reset that wipes the worker to a blank `session/new`.

## When to Apply

Apply whenever bridging turn-level undo/redo or history rewriting onto a stateful ACP backend that lacks server-side truncation, and whenever comparing hub transcript turn counts against backend replay counts.

## Examples

- `SessionTranscript::expected_acp_user_turns()` returns `self.acp_expected_user_turns.unwrap_or_else(|| self.messages.iter().filter(|m| m.role == MessageRole::User).count())`.
- `load_saved_session_op` hydrates empty existing stubs from paginated `ListSavedSessions` + `load_saved_session_snapshot` so resumed chats no longer hit `replayed_user_turns > 0` vs `expected_user_turns == 0`.

See also [agy-hub-shadow-git-turn-snapshots.md](./agy-hub-shadow-git-turn-snapshots.md) and [agy-hub-turn-state-lock-ordering-and-pump-guard.md](./agy-hub-turn-state-lock-ordering-and-pump-guard.md).

## References

0
