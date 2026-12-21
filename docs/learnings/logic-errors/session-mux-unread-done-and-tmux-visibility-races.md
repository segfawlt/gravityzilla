---
title: Session-Mux Unread Completion Lifecycle and Async Tmux Visibility Races
category: logic-errors
module: pi/extensions/session-mux/index.ts
tags: [session-mux, tmux, heartbeat, concurrency, agent-settled, visibility, focus]
problem_type: logic-error
date: 2026-12-18
last_updated: 2026-12-21
---

# Session-Mux Unread Completion Lifecycle and Async Tmux Visibility Races

## Problem

Tracking an unread finished indicator (`unreadDone`) for background `session-mux` panes across `tmux` window swaps, detached sessions, and split panes introduces overlapping asynchronous visibility checks and subtle lifecycle edge cases. Naive `agent_end` triggers, `tmux` pane queries, and terminal input listeners either miss real background completions, wipe unread ticks during concurrent swaps, or leave `parkedInMux` stuck out of sync.

## Symptoms

- Querying only `#{session_name}\t#{window_active}\t#{pane_active}` marks panes in detached or unattached `tmux` sessions (after `switch-client` to another session) as actively viewed, suppressing `unreadDone` when a background run finishes.
- Clearing `unreadDone` inside raw `onTerminalInput` treats `tmux` / terminal focus-out escapes (`\x1b[O`) as user activity, erasing the finished tick the moment the user leaves a split pane.
- Firing `getTmuxPaneVisibilityAsync()` from both `checkParkedInMuxAsync()` (`swap-seq` watcher, `1500 ms` split poll, `input`) and `agent_settled` allows slower pre-swap responses to wipe newly recorded `unreadDone` ticks or revert `parkedInMux` back to `false` (unpausing a parked sidebar).

## What Didn't Work

- Using `agent_end` to record `unreadDone`: Pi fires `agent_end` before automatic retries, compaction, or queued continuations; only `agent_settled` confirms the run truly yielded idle.
- Relying on cached `parkedInMux` inside `agent_settled`: the `120 ms` debounce on `mux/swap-seq` lags behind actual `tmux swap-pane` transitions.
- Sharing a single `visSeq` gate that discards `agent_settled` whenever any `checkParkedInMuxAsync()` overlaps: an unrelated swap between two other panes bumps `visSeq` and would silently drop a valid background completion.

## Solution

1. **Require `session_attached` and terminal input filtering ([tmux-pool.ts](../../../pi/extensions/session-mux/tmux-pool.ts), [index.ts](../../../pi/extensions/session-mux/index.ts)):** Query `#{session_name}\t#{window_active}\t#{pane_active}\t#{session_attached}` in `getTmuxPaneVisibilityAsync()` (requiring `sessionAttached && windowActive && paneActive && !parked`), settle `unreadDone` only in `agent_settled` when `!event.aborted && didLastTurnFinishCleanly()`, and ignore `\x1b[O` focus-out sequences in `ctx.ui.onTerminalInput`.
2. **Decouple `runSeq` and `visSeq` across concurrent visibility checks ([index.ts](../../../pi/extensions/session-mux/index.ts)):**
   - `runSeq` tracks turn and focus-clear generations (`session_start`, `agent_start`, `turn_start`, `clearUnreadDone()`, `session_shutdown`) and cancels stale `agent_settled` completion writes.
   - `visSeq` tracks visibility-query ordering. `checkParkedInMuxAsync()` captures `reqVisSeq = ++visSeq`, exits if `visSeq !== reqVisSeq`, and guards its `.finally()` cleanup (`if (visSeq !== reqVisSeq) return;`) so a stale check invalidated by `clearUnreadDone()` (`visSeq += 1`) never clears `visCheckInFlight` for a newer in-flight query. `agent_settled` captures `settleVisSeq = ++visSeq` before querying `tmux`, checks `visIsLatest = visSeq === settleVisSeq`, bumps `visSeq` only when `visIsLatest`, updates `parkedInMux` only when `visIsLatest`, and still records `unreadDone` whenever `!vis.isActivelyViewed`.
3. **Enforce `!(busy && unreadDone)` in the heartbeat store ([heartbeat.ts](../../../pi/extensions/session-mux/heartbeat.ts)):** Normalize `unreadDone` to `undefined` whenever `busy` is `true` in `start()`, `update()`, and `readHeartbeatFile()`.

## Why This Works

Separating turn ownership (`runSeq`) from snapshot freshness (`visSeq`) prevents older `tmux` subprocesses from overwriting newer `parkedInMux` state or clearing fresh `unreadDone` flags, while ensuring unrelated `swap-seq` broadcasts never drop a legitimate background finish. Filtering `\x1b[O` and checking `#{session_attached}` keeps focus-clear detection accurate across both pooled panes and multi-session `tmux` splits.

## Prevention

- Never mark background turn completion on `agent_end`, and never accept a `tmux` visibility result without `#{session_attached}` and a monotonic sequence check against concurrent swaps.
- Guard every multi-source state transition touching `parkedInMux` or `unreadDone` with deterministic mocked-`tmux` race tests in [session-mux.test.mjs](../../../pi/extensions/session-mux/tests/session-mux.test.mjs); see [Session-Mux Runner Exit Ranking and Direct-Shell Quit Swapping](../integration-issues/session-mux-runner-exit-and-direct-shell-quit.md) and [Pi Gemini-Web Post-Stream Cloud Subagents Outlive agent_settled](./pi-gemini-web-post-stream-cloud-busy-and-unread-done.md).

## References

0
