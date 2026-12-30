---
title: Enforce irreversible compaction floor in .turns.json, skip dead /compact stubs, and sync margin before locking transcript
category: logic-errors
module: crates/agy-hub/src/store/transcript_store.rs
tags: [agy-hub, compaction, revert, redo, turns-json, lock-ordering, history]
problem_type: logic-error
date: 2026-12-30
---

# Enforce Irreversible Compaction Floor in `.turns.json`, Skip Dead `/compact` Stubs, and Sync Margin Before Locking Transcript

## Problem

Adding an irreversible compaction floor (`compacted_through_msg_id`) and History tab metadata (`reverted_prompts`) exposed four non-obvious traps across `agy-hub`:

1. `save_turn_state`, `save_turn_state_async`, and `rewrite_transcript_locked` deleted `<sid>.turns.json` whenever `checkpoints`, `reverted_turns`, `needs_backend_branch`, and `acp_expected_user_turns` were empty, silently erasing a floor-only compaction marker on restart.
2. Scanning `messages[idx + 1..]` for a legacy `/compact` fallback falsely sealed failed or cancelled `/compact` prompts whenever a later unrelated turn succeeded (or when a cancelled `/compact` streamed partial assistant text with `error: None`).
3. Allowing manual `/compact` while reverted turns were pending (`branching == true`) ran compaction on the un-rewound backend ACP session containing discarded turns, then wiped `reverted_turns` while keeping `needs_backend_branch = true`.
4. Moving `meta_store.read()` above `sync_session_margin_from_disk()` in `get_session_detail_op` captured stale `margin_preview` (`None`) even though `sync_session_margin_from_disk` is synchronous and updates `meta_store`.

## Symptoms

- Restarting `agy-hub` after compacting with zero remaining checkpoints dropped `compacted_through_msg_id`.
- On `[u1, a1, /compact FAIL, u2, a2]`, reverting `u2` succeeded and then reverting `u1` returned `409 Conflict "Cannot revert compacted turns"`.
- Reverting a turn immediately behind a failed `/compact` stub was blocked when `revert_turn_op` rejected `is_compact_prompt_text` unconditionally.
- `tests::sync_margin_updates_detail_summary_mid_turn_and_post_turn_settle` failed with `summary.margin_preview.goal == None` instead of `Some("initial goal")`.

## What Didn't Work

- Duplicating legacy `/compact` fallback scanning in the TUI drifted on `Working` phase gating and repeated the `messages[idx + 1..]` bug.
- Reading `meta_store` after dropping `t_guard` in `get_session_detail_op` risked pairing a newer `snapshot_seq`/`summary` with older `reverted_prompts` or `compacted_through_msg_id`.

## Solution

1. Add `PersistedTurnState::is_empty()` including `self.compacted_through_msg_id.is_none()`, and use `state.is_empty()` at all three `.turns.json` save/rewrite sites.
2. Keep one owner for `effective_compacted_through_msg_id()` in `SessionTranscript`: prefer persisted `compacted_through_msg_id`, and restrict legacy fallback strictly to the immediate reply `self.messages.get(idx + 1)` excluding `"ACP worker error:"` and `"[compact cancelled]"`. Append `"[compact cancelled]"` in `pumps.rs` when `is_compact && !turn_ok && error.is_none()`.
3. Reject `manual_compact && branching` with `409 Conflict` in `send_prompt_op` before mutating `meta_store` or `SessionTranscript`.
4. In `revert_turn_op`, scan non-mutatingly past trailing dead `/compact` stubs strictly above `compaction_floor_index()`, and call `t_guard.messages.truncate(scan_end)` only after finding a valid revertable user turn above the floor.
5. In `get_session_detail_op`, call synchronous `sync_session_margin_from_disk(&sid, false)` **before** acquiring `t_arc.lock().await`, then capture `(hub_epoch, snapshot_seq, summary)` inside the `t_guard` critical section so margin, transcript, and history metadata share one atomic cut.
6. Keep `reverted_prompt_summaries()` in **forward** order over `self.reverted_turns` because `revert_turn_op` pops newest-first and pushes sequentially, making index `0` chronologically newest.

## Why This Works

Making `.turns.json` the single durable owner of `compacted_through_msg_id` eliminates hub/TUI drift and survives restart even with zero checkpoints. Ordering `sync_session_margin_from_disk` before `t_arc.lock().await` preserves the `SessionTranscript -> MetaStore` lock order while ensuring `summary.margin_preview` is fresh before `snapshot_seq` is read.

## Prevention

- Any new field added to `PersistedTurnState` must be checked inside `PersistedTurnState::is_empty()`.
- Keep regression tests for: floor-only `.turns.json` persistence, `[u1, a1, /compact FAIL, u2, a2]` legacy fallback, cancelled `/compact` marker, `/compact` rejected while `branching == true`, trailing dead `/compact` skip on revert, and `[turn 3, turn 2]` forward-order `reverted_prompts`.
- See also [agy-hub-acp-staged-revert-expected-user-turns.md](./agy-hub-acp-staged-revert-expected-user-turns.md) and [agy-hub-turn-state-lock-ordering-and-pump-guard.md](./agy-hub-turn-state-lock-ordering-and-pump-guard.md).

## References

0
