---
title: "Session-mux runner signal exit ordering, empty tmux pane snapshots, and refresh latches"
category: logic-errors
module: pi/extensions/session-mux/runner.mjs
tags: [session-mux, tmux, runner, sighup, swap-seq, concurrency, refresh-latch]
problem_type: logic-error
date: 2026-12-20
---

# Session-mux runner signal exit ordering, empty tmux pane snapshots, and refresh latches

## Problem

Cross-window left-sidebar updates in `pi/extensions/session-mux/` dropped external terminal exits (`SIGHUP`/`SIGTERM`, `_pi-mux` pool exits, split-pane closes), dropped overlapping tmux/saved-session refreshes, and risked wiping cached pane membership on transient tmux errors.

## Symptoms

- Closing a terminal window left its heartbeat file behind until stale pruning ran, and sibling windows stayed out of date until the user clicked or focused them.
- Rapidly closing multiple chats overlapped `refreshLiveTmuxSnapshotAsync` or `SessionMuxPicker.#reloadSavedSessionsAsync` calls, dropping follow-up refreshes.
- Forwarding `SIGHUP`/`SIGTERM` with an immediate `broadcastPaneExit()` suppressed `notifyMuxSwap()` after `child.on("exit")` later swapped panes.
- A timed-out `listAllTmuxPanesAsync()` returned an empty `Set`, which would overwrite `cachedAllPanes`/`cachedPoolPanes` and flash pooled panes as split-visible.

## What Didn't Work

- Calling `broadcastPaneExit()` inside `onTermSignal`: it flipped `broadcastedExit = true` and unlinked the heartbeat while the child was still exiting, so `child.on("exit")` skipped broadcasting the subsequent `swap-pane` or `select-pane`.
- Deferring `clearUnreadDone()` on `\x1b[I` to async `checkParkedInMuxAsync()`: tmux only delivers focus-in escapes to the active pane, and existing tests expect synchronous clearing when `\x1b[I` arrives.
- Relying on `rename`-only `fs.watch` events for dead-PID cleanup when a process dies via `SIGKILL` without touching `swap-seq`.

## Solution

1. In `runner.mjs`, forward `SIGHUP`/`SIGTERM` to the child and leave `broadcastPaneExit()` to `child.on("exit")` after pane teardown (with a 1.5 s `.unref()` `SIGHUP` fallback timer emitting right before `process.exit(129)`). Unlink the heartbeat only when `pid === childPid || !isPidAlive(pid)`, and emit `notifyMuxSwap` on every exit path when `TMUX_PANE` is set.
2. In `session-mux/index.ts`, add `pendingTmuxRefresh` and `pendingTmuxRefreshForce` trailing latches, always query both `listAllTmuxPanesAsync` and `listPoolPanesAsync`, and update `cachedAllPanes`/`cachedPoolPanes` only when `allPanes.size > 0`.
3. In `session-mux/sidebar.ts`, run a 2 s `.unref()` `livePollMs` sweep using `refresh({ skipProgressIfUnchanged: true })` (zero progress worker calls when idle), clear `#visual` when its `anchorKey` vanishes, and prune `#confirm.items` on close/drift without falling back to deleted snapshots.
4. In `session-mux/switcher.ts`, guard `#syncExternalArchivedFiles` with `#archiveWriteCount`, latch overlapping saved-session reloads with `#pendingSavedReload` and `#renameSeq`, reload saved sessions only on `liveChanged`, and guard `cancel()` with `#cancelled`.

## Why This Works

Emitting `swap-seq` after the pane swap guarantees sibling windows observe the final tmux topology rather than a pre-swap transient state. Trailing boolean latches ensure burst exits coalesce into one guaranteed trailing query, and ignoring empty `listAllTmuxPanesAsync` results prevents transient tmux timeouts from corrupting stale-pane and split-icon state.

## Prevention

Keep regression tests in `pi/extensions/session-mux/tests/session-mux.test.mjs` covering `SIGHUP` and `_pi-mux` pool exits in `runner.mjs`, overlapping `\x1b[I` tmux refreshes, idle `livePollMs` dead-PID pruning with quiet unchanged progress calls, `#confirm` target pruning, and external archive sync in `SessionMuxPicker`.

See also: [Session-Mux swap-seq unlink ordering, debounce pool-query clobber, and parked pre-rendering](./session-mux-swap-seq-debounce-and-parked-prerender.md) and [OpenedSessionsSidebar Misses Post-Turn Progress Updates Under rename-Only Heartbeat Watching](../integration-issues/session-mux-sidebar-utimes-watcher-settle-poll.md).

## References

0
