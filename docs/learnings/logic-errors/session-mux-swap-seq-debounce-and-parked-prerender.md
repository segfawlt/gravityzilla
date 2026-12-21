---
title: "Session-Mux swap-seq unlink ordering, debounce pool-query clobber, and parked pre-rendering"
category: logic-errors
module: pi/extensions/session-mux/index.ts
tags: [session-mux, tmux, swap-seq, cleanup-worker, debounce, parked, focus, concurrency]
problem_type: logic-error
date: 2026-12-20
---

# Session-Mux swap-seq unlink ordering, debounce pool-query clobber, and parked pre-rendering

## Problem

Cross-window left-sidebar updates lagged or flashed stale sessions and fake split icons (`◫`) on tab switch, and `swap-seq` broadcasts or blur checks could be silently dropped under concurrent filesystem events or `visSeq` bumps.

## Symptoms

- Closing the current session left sibling windows stale until another action occurred, even though `cleanup-worker.mjs` had a `swapSeqPath` write.
- Parked `_pi-mux` panes showed stale rows for a split second after swapping back into view.
- Newly spawned background panes flashed `◫` until `listPoolPanesAsync()` completed.
- A `ui-state.json` event arriving within 120 ms after `swap-seq` dropped `triggerTmuxPoolQuery = true`, and concurrent `checkParkedInMuxAsync()` calls dropped `{ checkBlurOnInactive: true }`.

## What Didn't Work

- Writing `swapSeqPath` inside `if (heartbeatPath && existsSync(heartbeatPath))` in `cleanup-worker.mjs`: `runCurrentSessionOp` and `session_shutdown` call `tracker.stop()`, which unlinks `heartbeatPath` before `cleanup-worker.mjs` runs.
- Gating sidebar structural refresh on `!isSidebarPausedNow()`: parked panes stopped refreshing their cached render buffer entirely, causing a visible jump on tab switch.
- Passing `{ checkBlurOnInactive: true }` only as a per-call argument: any overlapping `checkParkedInMuxAsync()` or `visSeq += 1` discarded the caller's blur check when `visSeq !== reqVisSeq`.

## Solution

- In `cleanup-worker.mjs`, write `swapSeqPath` outside `existsSync(heartbeatPath)` whenever `!claimedByOther` after killing `oldPaneId`.
- Separate `isSidebarRenderableNow()` (ignores `parkedInMux`) from `isSidebarPausedNow()` (pauses spinner and `brain-worker` polling timers), and force `refreshLiveTmuxSnapshotAsync(true)` plus `setPaused(false)` redraw on unpark.
- In `loadLiveSnapshot()`, when `cachedAllPanes.size > 0`, treat fresh live heartbeats with `hb.paneId !== selfPane && !cachedAllPanes.has(hb.paneId)` as pooled until the async tmux snapshot catches up.
- Latch `pendingMuxPoolQuery = pendingMuxPoolQuery || triggerTmuxPoolQuery` in `scheduleMuxRefresh()` and latch `pendingBlurCheck` across `visSeq` bumps (clearing on `session_start`, `session_shutdown`, `\x1b[I`, and real user input).

## Why This Works

Broadcasting `swap-seq` after process/pane teardown guarantees sibling windows notice clean exits even when the exiting Pi already removed its own heartbeat. Latching boolean intent flags (`pendingMuxPoolQuery`, `pendingBlurCheck`) prevents debouncers and monotonic sequence gates from losing one-shot follow-up actions.

## Prevention

- Never nest post-exit broadcast writes inside `existsSync(heartbeatPath)` when `tracker.stop()` runs prior to worker spawn.
- Whenever a debounced callback or sequence-gated async query accepts an optional escalation flag, latch that flag at module scope and consume it only when the winning execution runs.
- Related: [Session-Mux Unread Completion Lifecycle and Async Tmux Visibility Races](./session-mux-unread-done-and-tmux-visibility-races.md) and [Session-mux runner signal exit ordering, empty tmux pane snapshots, and refresh latches](./session-mux-runner-exit-and-tmux-refresh-latches.md).

## References

0
