---
title: Resolve hub git backfill from existing entry cwd and persist boot dirty flags
category: logic-errors
module: crates/agy-hub/src/coordinator/lifecycle.rs
tags: [agy-hub, git, worktree, backfill, meta-store, boot-persistence, rev]
problem_type: logic-error
date: 2027-01-02
---

# Resolve Hub Git Backfill From Existing Entry cwd and Persist Boot Dirty Flags

## Problem

When `agy-hub` added `primary_repo_path` and `worktree_name` to `GitSummary`, existing sessions needed lazy backfill in `load_saved_session_op`, `open_web_chat_op`, and `MetaState::from_persisted_file`. Initial backfill logic caused three subtle defects: cross-repo metadata corruption on reopened sessions, silent client staleness without a `rev` bump, and boot backfills dropped on restart.

## Symptoms

- Reopening an existing web chat in `/repo-a` while viewing a session in `/repo-b/.worktrees/wt-b` stamped `/repo-b`'s `primary_repo_path`, `worktree_name`, `worktree_path`, and `branch` onto `/repo-a`'s session without changing `entry.cwd`.
- Calling `load_saved_session_op` on an existing empty session from a different caller `cwd` risked the same cross-repo mismatch.
- `open_web_chat_op` emitted `HubPayload::SessionUpsert` after backfilling `entry.git` without incrementing `entry.rev` or updating `entry.updated_at_ms`.
- `MetaState::from_persisted_file` marked `st.mark_dirty(true)` when backfilling legacy persisted entries, but `AppContext::new` initialized `let mut boot_meta_dirty = false;`, so if a linked worktree was deleted before the next unrelated mutation saved `meta.json`, the backfilled metadata disappeared after restart.

## What Didn't Work

Backfilling existing entries from `resolved_git` computed for the caller's request `cwd` (`final_cwd`/`resolved_cwd`) failed because `open_web_chat_op` matches existing sessions by `(active_cid, account)` and `load_saved_session_op` matches by `acp_session_id` regardless of caller `cwd`. Calling `st.mark_dirty(true)` inside `MetaState::from_persisted_file` also did not persist because `AppContext::new` gated its startup write solely on its local `boot_meta_dirty` flag.

## Solution

1. Snapshot `existing_cwd` from `self.meta_store.read()` before releasing the lock, resolve `existing_backfill_git` via `git_summary_for_cwd(Path::new(existing_cwd), None)` outside locks, and inside `self.meta_store.write()` run a shared `backfill_missing_git_metadata` helper only when `existing_cwd.as_deref() == Some(entry.cwd.as_str())`.
2. In `open_web_chat_op`, return a `bool` from `backfill_missing_git_metadata` and bump `entry.rev` plus `entry.updated_at_ms` whenever `entry.git` changed.
3. In `crates/agy-hub/src/lib.rs`, initialize `let mut boot_meta_dirty = meta_state.flush_pending;` so mutations flagged by `MetaState::from_persisted_file` flush to `meta.json` at startup.
4. Keep `git_summary_for_cwd` assigning `out.branch = info.branch;` unconditionally so detached `HEAD` clears stale branches instead of preserving them.

## Why This Works

Session identity on reopen paths is keyed by provider session ID (`active_cid` or `acp_session_id`), not request `cwd`. Reading `existing_cwd` before lock reacquire and guarding equality guarantees filesystem inspection runs outside `meta_store` locks while never mixing two repositories' metadata. Seeding `boot_meta_dirty` from `meta_state.flush_pending` connects `MetaState::from_persisted_file` dirty tracking to `AppContext::new`'s boot write path.

## Prevention

- Test `open_web_chat_op` on an existing `/repo-a` session called with `cwd` pointing at `/repo-b/.worktrees/wt-b`, asserting `primary_repo_path == None`, `worktree_name == None`, `branch == Some("main")`, and `rev >= 2`.
- Assert `restored.flush_pending` after `MetaState::from_persisted_file` backfills a legacy persisted session pointing at a linked worktree.
- See also [margin-git-worktree-and-workspace-resolution.md](../integration-issues/margin-git-worktree-and-workspace-resolution.md) for pure-FS `.git` inspection invariants.

## References

0
