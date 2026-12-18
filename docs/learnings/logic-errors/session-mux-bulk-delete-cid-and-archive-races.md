---
title: Session-Mux Bulk Delete Shared-CID Races, Saved-Session Load Ordering, and Current-Last Safety
category: logic-errors
module: pi/extensions/session-mux/switcher.ts
tags: [session-mux, bulk-actions, shared-cid, archive, concurrency, rollback, visual-select]
problem_type: logic-error
date: 2026-12-18
---

# Session-Mux Bulk Delete Shared-CID Races, Saved-Session Load Ordering, and Current-Last Safety

## Problem

Bulk delete, archive, and close operations in `SessionMuxPicker` (`Alt+S`) and `OpenedSessionsSidebar` (`Alt+H`) can corrupt shared Antigravity conversations, lose archive state on errors, or shut down the current session before reporting earlier batch failures if async initialization, file reference trimming, and failure gates are not ordered strictly.

## Symptoms

- Triggering delete on a live session right after opening `Alt+S` (before asynchronous `loadSavedSessions()` finished) passed an empty `#savedSessions` array into `otherSessionFiles`, causing `isCidReferencedElsewhere()` to treat a shared Antigravity conversation as unreferenced and delete it.
- `#initializeAsync()` could overwrite `#savedSessions` with stale disk results after an in-flight delete had already removed an entry.
- Batch-deleting two forked `.jsonl` sessions that shared an Antigravity CID checked the original immutable `otherFiles` snapshot on both deletes, leaving the orphaned Antigravity CID alive.
- Archiving opened sessions through `SessionMuxPicker` closed live panes via `onCloseSession` with `cleanupEmptySessionFile = true` before persisting `archivedSessions`, allowing child `session_shutdown` or `closeBackgroundLiveSession()` to unlink empty `.jsonl` files while leaving stale archive entries.
- Running a bulk operation that included the current session still triggered `current-session-op` / `onCurrentOp` shutdown even when earlier non-current items failed (`failed > 0`), discarding failure notices.

## What Didn't Work

- Reading `this.#savedSessions` synchronously in `#executeDelete` and `#executeBulkAction` when `#loadingSaved` is still `true` leaves `otherFiles` incomplete.
- Mutating `#archivedFiles` in place without taking a snapshot or awaiting async `onArchiveChange` allows sync/async write failures to leave in-memory UI state out of sync and overwrite `"Archive save failed"` with `"Archived ..."`.
- Guarding `OpenedSessionsSidebar` actions only with per-file `#busyFiles` leaves `currentItem` unprotected across `await #onCurrentOp` unless an explicit `#opInFlight` flag spans the full operation.

## Solution

1. **Synchronize initial saved-session loading and track deletions ([switcher.ts](../../../pi/extensions/session-mux/switcher.ts)):** Retain the active `#savedLoadPromise` inside `#initializeAsync()` and `await` it in `#executeDelete` and bulk `delete` before building `otherFiles`. Record deleted normalized paths in `#deletedSessionKeys` and filter them out when `#initializeAsync()` commits `#savedSessions`.
2. **Trim deleted paths sequentially during bulk deletes ([switcher.ts](../../../pi/extensions/session-mux/switcher.ts)):** Initialize `remainingOtherFiles` once before the loop and remove each successfully deleted file (raw and normalized) before invoking `onDeleteSession` for the next item so the final shared fork cleans up an otherwise orphaned Antigravity CID.
3. **Pre-persist archives with rollback and `{ forArchive: true }` ([switcher.ts](../../../pi/extensions/session-mux/switcher.ts), [index.ts](../../../pi/extensions/session-mux/index.ts)):** Snapshot `#archivedFiles` before mutating, propagate sync/async save failures via `#persistArchive()` (rolling back `#archivedFiles`, calling `#markDirtyAndRender()`, and preserving the error notice), persist archive entries before closing live panes with `{ forArchive: true }` (`cleanupEmptySessionFile = !opts?.forArchive`), and roll back only entries whose pane close failed. See also [Session-Mux Lazy Session Flushing, Close Fallback, and Archive SIGTERM Race](./session-mux-lazy-flush-and-close-fallback.md).
4. **Abort current-session shutdown on partial failures ([switcher.ts](../../../pi/extensions/session-mux/switcher.ts), [sidebar.ts](../../../pi/extensions/session-mux/sidebar.ts)):** Only emit `current-session-op` / `onCurrentOp` when `failed === 0`. Otherwise keep the current session open and render a concise notice (`1 failed; kept current`) sized to fit narrow 34-column sidebars. Guard `OpenedSessionsSidebar` with `#opInFlight` across `await #onCurrentOp`.

## Why This Works

- Waiting on `#savedLoadPromise` ensures `isCidReferencedElsewhere()` inspects every surviving saved `.jsonl` session before cleaning an Antigravity conversation.
- Updating `remainingOtherFiles` after each successful deletion mirrors on-disk state across sequential fork removals without re-scanning all sessions per item.
- Persisting archives ahead of pane termination (with error rollback) closes the window where dying panes delete empty archived `.jsonl` files, while gating current-session exit on `failed === 0` prevents silent partial batch failures.

## Prevention

- Never compute `otherSessionFiles` for `deleteSessionAndConversation()` while `loadingSaved` is `true` without awaiting `#savedLoadPromise`.
- Never execute a destructive `current-session-op` shutdown at the end of a multi-item batch if any non-current item failed.
- Keep sidebar error/status strings concise enough (`<= 30` chars) that critical context like `kept current` is not truncated in 34-column right-dock panes.

## References

0
