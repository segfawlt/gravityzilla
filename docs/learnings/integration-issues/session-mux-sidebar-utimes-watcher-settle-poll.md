---
title: "OpenedSessionsSidebar misses post-turn progress updates under rename-only heartbeat watching"
category: integration-issues
module: pi/extensions/session-mux/sidebar.ts
tags: [pi-extensions, session-mux, fs-watch, heartbeat, utimes, polling, timers]
problem_type: integration-issue
date: 2026-12-20
---

# `OpenedSessionsSidebar` Misses Post-Turn Progress Updates Under `rename`-Only Heartbeat Watching

## Problem

In `pi/extensions/session-mux/`, `SessionHeartbeatTracker` updates idle heartbeat files in place via `utimesSync()`, which emits `change` events rather than `rename` events. Meanwhile, `hbWatcher` in `pi/extensions/session-mux/index.ts` triggers `scheduleMuxRefresh()` only when `eventType === "rename"`. Once a session finished a turn and switched from `busy: true` to `busy: false`, `OpenedSessionsSidebar` did not re-poll `brain-worker` afterward, so delayed `outcome.json` settlements (~10–15 seconds post-turn) and mid-turn step updates never appeared until an unrelated pane opened, closed, or focused.

## Symptoms

- Task count pills in the left sessions sidebar stayed stale during long tool turns or after a turn finished and `outcome.json` flipped the count from `2/3` to `3/3`.
- Updating `doneCount` or `totalCount` without changing `pill` text (for example on taskless follow-ups where `pill` stays `""`) did not trigger a re-render because `#refreshProgress()` compared only `pill` and `status`.

## What Didn't Work

- Changing `hbWatcher` to react to every `change` event from `utimesSync()` heartbeat ticks every 2 seconds across all open panes: that wakes tmux refresh and filesystem checks continuously even when every session is idle.
- Relying on the spinner timer (`110 ms`) to drive progress polls: the spinner only updates animation frames for already-busy rows and performs no worker calls.

## Solution

1. **Add bounded active and settle progress timers inside `OpenedSessionsSidebar`** (`pi/extensions/session-mux/sidebar.ts`):
   - While any item is busy, poll `#refreshProgress()` every `2000 ms` (`active` mode).
   - When the sidebar transitions from busy to idle (`this.#hadBusyItems && !anyBusy`), switch to a bounded `3000 ms` settle poll for `20_000 ms` (`settle` mode), then stop automatically without resetting the window on repeated idle refreshes.
   - Call `.unref?.()` on both timers and clear them in `setPaused(true)` and `dispose()`.
2. **Detect `doneCount` and `totalCount` changes in `#refreshProgress()`** alongside `pill` and `status` so switcher and preview data stay fresh.
3. **Expose optional `activeProgressPollMs`, `settlePollMs`, and `settleWindowMs` options** so unit tests can exercise the busy-to-idle transition and window expiry quickly without mocking globals.

## Why This Works

Bounding progress polling strictly to active runs and a 20-second post-turn settle window catches both mid-turn `update_steps` advances and delayed `outcome.json` writes while leaving idle panes completely quiet. Because `settle` mode does not restart its timer on unrelated idle `refresh()` calls, the window always terminates cleanly.

## Prevention

In `pi/extensions/session-mux/tests/session-mux.test.mjs`, keep the `OpenedSessionsSidebar` timer test asserting that `busy: true -> busy: false` starts `hasProgressPollTimer`, picks up a delayed `2/3 -> 3/3` poll response, expires cleanly after `settleWindowMs`, and clears immediately on `setPaused(true)` and `dispose()`.

See also: [Pi Step Progress Parity and `outcome.json` Cache Invalidation](../logic-errors/pi-step-progress-parity-and-outcome-cache.md).

## References

0
