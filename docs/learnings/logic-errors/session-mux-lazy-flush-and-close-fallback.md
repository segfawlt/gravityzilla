---
title: Session-Mux Lazy Session Flushing, Close Fallback, and Archive SIGTERM Race
category: logic-errors
module: pi/extensions/session-mux/index.ts
tags: [session-mux, session-manager, lazy-flush, empty-session, archive, sigterm]
problem_type: logic-error
date: 2026-12-18
last_updated: 2026-12-18
---

# Session-Mux Lazy Session Flushing, Close Fallback, and Archive SIGTERM Race

## Problem

Closing an active session in `session-mux` inside `tmux` always created and pre-flushed a new empty session instead of switching to existing live sessions, and pre-writing `.jsonl` headers before spawning `pi --session` disabled Pi's lazy persistence so unused chats littered disk with empty files.

## Symptoms

- Closing, archiving, or deleting the active chat in `session-mux` spawned a fresh `(empty session)` window even when other live chats or `tmux` windows were open.
- Starting new chats via `Alt+S`, `/new`, or close operations left behind 157-byte (header-only) and 450-byte (header + `model_change` + `thinking_level_change`) `.jsonl` files whenever the user closed without sending a message.
- Sending `SIGTERM` to close a background empty session triggered Pi's `session_shutdown` handler (`reason: "quit"`) before `archiveBackgroundSession()` recorded the archive entry, risking deletion of an intentionally archived file.

## What Didn't Work

- Calling `flushSessionFile(sm)` before `pi --session <path>` sets `SessionManager.flushed = true` inside `_setSessionFile()` when the file already exists on disk, bypassing Pi's `_hasConversation()` gate that normally defers creating `.jsonl` files until a user or assistant message is appended.
- Writing `archivedSessions` only after `closeBackgroundLiveSession()` finishes leaves a window during `SIGTERM` shutdown where the dying child's `session_shutdown` handler treats the session as unarchived and unlinks an empty unnamed file.
- Relying on the sidebar's `#busyFiles` guard alone does not protect `runCurrentSessionOp()` against rapid double-triggers because current-pane ops bypass `#busyFiles` and yield across `await readTmuxLiveHeartbeatsAsync()`.

## Solution

1. **Omit `--session` for new tmux sessions ([index.ts](../../../pi/extensions/session-mux/index.ts), [tmux-pool.ts](../../../pi/extensions/session-mux/tmux-pool.ts)):** Made `SpawnAndSwapOptions.sessionFile` optional and added `sessionDir` (`--session-dir` passed only when `resolveCustomSessionDir()` detects non-default storage). `createNewSessionInDir` (tmux), `session_before_switch` (`"new"`), and `session_before_fork` (`!targetLeafId`) spawn `pi` without `flushSessionFile()`, preserving `flushed = false`.
2. **Swap fallback sessions instead of spawning blanks ([lifecycle.ts](../../../pi/extensions/session-mux/lifecycle.ts), [index.ts](../../../pi/extensions/session-mux/index.ts)):** Added `rankFallbackLiveSessions()` / `pickFallbackLiveSession()` (`nonEmpty -> mtimeMs -> busy -> sameCwd -> paneNum -> paneId`) and updated `runCurrentSessionOp()` with a `currentOpInFlight` guard to activate ranked `_pi-mux` panes first, then ranked visible panes, or shut down cleanly with zero new files when none remain.
3. **Clean strictly empty unnamed `.jsonl` files while protecting archives ([lifecycle.ts](../../../pi/extensions/session-mux/lifecycle.ts), [cleanup-worker.mjs](../../../pi/extensions/session-mux/cleanup-worker.mjs), [index.ts](../../../pi/extensions/session-mux/index.ts)):** Added `isEmptyUnnamedSessionFile()` (requiring `>0B`, `<=65536B`, valid JSON on every line, `type === "session"` first entry, and only `model_change` or `thinking_level_change` entries afterward). Unlinks empty files on `op === "close"` in `cleanup-worker.mjs`, `closeBackgroundLiveSession()`, and `session_shutdown` (`reason: "quit"`), skipping archived paths. `archiveBackgroundSession()` persists `archivedSessions` before sending `SIGTERM` and rolls back on failure.

## Why This Works

- Without `--session`, Pi creates an in-memory `SessionManager` with `flushed = false` and writes the `.jsonl` file only once `_hasConversation()` sees a real user or assistant message.
- Strict line-by-line JSON validation in `isEmptyUnnamedSessionFile()` guarantees files containing user messages, explicit `session_info` names, compactions, or corrupt JSON are never deleted.
- Persisting archive membership before `SIGTERM` and checking `readArchivedSessions()` inside `session_shutdown` closes the race where signal teardown runs before the parent finishes closing the child.

## Prevention

- Never call `flushSessionFile()` + `--session` when spawning a brand-new session in tmux unless a pre-existing `parentSession` or branched history entry (`targetLeafId`) must be materialized before startup; see also [Session-Mux Spawn Rollback, Shutdown Abort, and Ready-Env Leak](./session-mux-spawn-rollback-abort-and-ready-env-leak.md) and [Session-Mux Runner Exit Ranking and Direct-Shell Quit Swapping](../integration-issues/session-mux-runner-exit-and-direct-shell-quit.md).
- Always persist `archivedSessions` (with rollback on error) before signaling a live child process when archiving an opened session.
- Gate `runCurrentSessionOp` with an in-flight flag across `await` boundaries and iterate ranked fallbacks rather than aborting after one stale pane.
- For bulk delete/archive coordination, shared-CID reference trimming, and partial-failure current-session gating in `SessionMuxPicker` and `OpenedSessionsSidebar`, see [Session-Mux Bulk Delete Shared-CID Races, Saved-Session Load Ordering, and Current-Last Safety](./session-mux-bulk-delete-cid-and-archive-races.md).

## References

0
