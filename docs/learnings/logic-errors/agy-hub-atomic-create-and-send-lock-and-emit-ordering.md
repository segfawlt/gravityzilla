---
title: Keep atomic create-and-send inside one lock, pre-check quota, and emit SessionUpsert first
category: logic-errors
module: crates/agy-hub/src/coordinator/lifecycle.rs
tags: [agy-hub, concurrency, lock-ordering, sse, quota, rollback, atomic-create]
problem_type: logic-error
date: 2026-12-30
---

# Keep atomic create-and-send inside one lock, pre-check quota, and emit SessionUpsert first

## Problem

Adding `initial_prompt` to `CreateSessionRequest` in `crates/agy-hub/src/coordinator/lifecycle.rs` initially inserted an `(empty session)` into `meta_store.sessions` with `suppress_initial_emit = true`, dropped both `meta_store` and the transcript lock, and then called `send_prompt_with_pre_tree(...)`. On error, it removed the session from `meta_store`, deleted the transcript, and cleaned up the auto-worktree.

## Symptoms

- Between `meta_store` drop and `send_prompt_with_pre_tree` re-acquiring locks, concurrent callers (`archive`, `prompt`, `resolve-launch`, `bootstrap`) could observe or mutate the uncommitted session. Rollback then deleted the session, transcript, and worktree with no `SessionRemoved` emit and no runtime abort, destroying a concurrent caller's active work.
- Selecting a 0%-quota model passed `External`-only pre-validation, created a worktree and snapshot, emitted and persisted a `Toast` (`inbox.json`) referencing the soon-deleted `session_id`, and then rolled back the session.
- Suppressing the initial `SessionUpsert` caused all three dispatch arms (`Gw`, `Acp`, `Mock`) to emit `HubPayload::MessageAppended` before `HubPayload::SessionUpsert`, sending messages for an unknown session ID over SSE.
- Explicit `CreateSessionRequest.title` was overwritten by the first 48 characters of `initial_prompt.text` because `entry.touched` was still `false`.

## What Didn't Work

Two-step insert-then-send with rollback on failure leaves an observable race window between locks and lets side effects (`Toast`, `inbox.json`) leak past rollback.

## Solution

1. Pre-validate `parent_id`, empty prompt, attachment count/bytes, `ProviderKind::External`, and `quota_exhausted` in `lifecycle.rs::create_session_op` before creating a worktree, capturing `pre_tree`, or allocating/loading a session transcript.
2. Lock the child transcript with `lock_owned().await` and pass `OwnedMutexGuard<SessionTranscript>` plus an uninserted `Option<SessionMetaEntry>` into `turns.rs::send_prompt_locked`.
3. Inside the single `meta_store.write()` critical section, re-check `external_provider_unsupported` and `quota_exhausted` (skipping dangling `Toast` emits when `is_new_session`). Allocate `slot_number` and call `meta.insert_session(fresh_entry)` only after all fallible checks pass.
4. Auto-title only when `entry.title.trim().is_empty() || entry.title == "(empty session)"`.
5. Emit `HubPayload::SessionUpsert` before `HubPayload::MessageAppended` and persist `.turns.json` (`save_turn_state_async`) before `.jsonl` (`append_messages_locked`) across `Gw`, `Acp`, and `Mock` arms. On `Err`, `child_id` was never inserted into `meta_store`, so cleanup only removes the transcript and auto-worktree.

## Why This Works

Holding `OwnedMutexGuard<SessionTranscript>` through `send_prompt_locked` and deferring `meta.insert_session` until after every fallible gate eliminates the uncommitted-row visibility window without reversing the `SessionTranscript -> MetaStore` lock order documented in [agy-hub-turn-state-lock-ordering-and-pump-guard.md](./agy-hub-turn-state-lock-ordering-and-pump-guard.md).

## Prevention

- Keep regression tests in `crates/agy-hub/src/tests.rs`:
  - `atomic_create_and_send_skips_empty_upsert_and_persists_effort_and_mode` asserts no `"(empty session)"` upsert and asserts `SessionUpsert` precedes `MessageAppended`.
  - `atomic_create_and_send_rolls_back_session_transcript_and_worktree_on_send_error` asserts zero sessions, zero transcripts, zero worktrees/branches, zero `SessionUpsert`, and zero dangling `Toast` emits on 0% quota.

## References

0
