---
title: Evict transcript cache instead of unlinking from pumps and preflight trash restores
category: logic-errors
module: crates/agy-hub/src/coordinator/lifecycle.rs
tags: [agy-hub, trash, transcripts, concurrency, toctou, data-loss]
problem_type: logic-error
date: 2027-01-01
---

# Evict transcript cache instead of unlinking from pumps and preflight trash restores

## Problem

Three trash lifecycle races caused permanent transcript loss in `agy-hub`: deleting a streaming session could unlink `{sid}.jsonl` before `trash_session_sync` moved it to trash, a `pending_trash` flag risked leaking on cancelled HTTP `DELETE` futures and left TOCTOU gaps against Undo restore and failed-trash orphans, and `TrashStore::restore_session` skipped existing destination files before unconditionally removing the trash bundle.

## Symptoms

- Deleting an active non-empty session while an ACP or Gemini Web pump was flushing could produce a 0-message trash bundle whose `manifest.json` still reported `message_count > 0`.
- Restoring a trashed session when `{sid}.jsonl`, `{sid}.turns.json`, or an ACP artifact already existed at the destination silently deleted the trashed bundle while reporting restore success.
- Cancelling an in-flight `DELETE /v1/sessions/{id}` request could leave `sid` stuck inside `MetaState::pending_trash` until daemon restart.

## What Didn't Work

Adding a `MetaState::pending_trash` `HashSet<SessionId>` cleared manually after `trash_session(...).await` reduced the race window, but failed scoped re-review for two reasons: (1) a dropped HTTP request future skips manual cleanup so `sid` leaks in `pending_trash`, and (2) `remove_orphan_transcript_if_untrashed` dropped `meta_store.read()` before awaiting `remove_session_transcript`, so a late pump could still unlink a just-restored transcript or a failed-trash orphan left on disk.

## Solution

1. Remove `MetaState::pending_trash` and never call `remove_session_transcript` from streaming pumps, `get_session_detail_op`, or `append_transcript_if_exists`. Call `TranscriptStore::evict_cached(&sid)` instead.
2. In `append_transcript_if_exists`, `AcpSessionBound`, and `FallbackContextDelivered`, check `meta_store.read().sessions.contains_key(&sid)` while holding the per-session transcript mutex (`t_guard`) before writing to disk, preserving `SessionTranscript -> MetaStore` lock order with `meta_store` guards dropped before `.await`.
3. In `delete_session_op`, emit a `ToastSeverity::Error` toast on `trash_session` failure instead of logging only to stderr.
4. In `TrashStore::restore_session`, preflight `jsonl_dst`, `turns_dst`, and every validated ACP target with `fs::symlink_metadata(dst).is_ok()` and return `io::ErrorKind::AlreadyExists` before moving any file or removing `bundle_dir`.

## Why This Works

`TranscriptStore::get_or_load` only populates the in-memory map without writing to disk. Only `delete_session_op` (when `!should_trash`) and failed create/fork rollbacks own disk unlinking, so late pumps and readers can never race against trash bundling, failed-trash orphans, or Undo restores.

## Prevention

- Keep `removed_session_readers_and_late_appends_preserve_disk_transcript` in `crates/agy-hub/src/tests.rs`.
- Keep `restore_fails_with_already_exists_and_preserves_bundle` in `crates/agy-hub/src/store/trash_store.rs`.
- Audit any new `remove_session_transcript` call site to ensure it runs only for empty deletes or failed-creation rollbacks, never for removed sessions that may be trashed or restored.

## References

0
