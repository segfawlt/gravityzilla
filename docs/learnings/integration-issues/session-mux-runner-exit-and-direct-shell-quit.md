---
title: Session-Mux Runner Exit Ranking and Direct-Shell Quit Swapping
category: integration-issues
module: pi/extensions/session-mux/runner.mjs
tags: [session-mux, tmux, runner, exit-handling, swap-seq, env-isolation]
problem_type: integration-issue
date: 2026-12-18
---

# Session-Mux Runner Exit Ranking and Direct-Shell Quit Swapping

## Problem

Exiting a visible `session-mux` pane via `/quit` either swapped in a random or empty pool pane without waking its UI, risked switching into the hidden `_pi-mux` pool or dropping into a ghost fallback shell when other windows existed, or left background pool sessions stranded when `pi` was launched directly from a user shell without `runner.mjs`.

## Symptoms

- Quitting a visible `runner.mjs` pane picked `poolPanes[poolPanes.length - 1]` regardless of whether that pane held an empty or labeled session, and did not write `mux/swap-seq` so the swapped-in session kept its sidebar paused.
- Closing the last chat window when another `tmux` window or split was open spawned an extra interactive `SHELL` instead of closing the pane so `tmux` could switch back to the sibling window.
- Running `/quit` in a direct-shell `pi` session (not wrapped in `runner.mjs`) dropped back to the user's shell prompt and left background `_pi-mux` chats hidden with no easy way back.

## What Didn't Work

- Picking from `tmux list-panes -a` without subtracting `_pi-mux` pool panes allowed `visibleTarget` to select a pool pane and call `switch-client` into the hidden `_pi-mux` session whenever `swap-pane` raced with a dying pane.
- Triggering pane swaps inside `session_shutdown` unconditionally fired on `/reload` and double-swapped alongside `runner.mjs` exit handling.
- Leaving `PI_MUX_RUNNER=1` in `runner.mjs`'s own `process.env` risked leaking it into the sole-pane fallback shell, which would suppress direct-shell `/quit` recovery if the user later started `pi` there.

## Solution

1. **Ranked pool swap, sibling exit, and sole-pane shell ([runner.mjs](../../../pi/extensions/session-mux/runner.mjs)):** Captured `PI_MUX_AGENT_DIR` before deleting it prior to `spawn()`, passed `PI_MUX_RUNNER: "1"` only in the child env object, and deleted `PI_MUX_READY_FILE` plus `PI_MUX_RUNNER` on the next line. On visible pane exit:
   - Ranks `_pi-mux` heartbeats (`nonEmpty -> mtimeMs -> busy -> sameCwd -> paneNum`) and tries `swap-pane` across ranked panes plus `notifyMuxSwap(muxAgentDir)`.
   - If `_pi-mux` has no usable pane, excludes `_pi-mux` pane IDs from `list-panes -a`, focuses any live visible Pi pane + `notifyMuxSwap`, or exits without launching a shell when sibling panes exist in `currentSession`.
   - Spawns interactive `SHELL` only when the exiting pane is the sole pane across the session, pool, and live Pi panes.
2. **Scoped direct-shell `/quit` swap ([index.ts](../../../pi/extensions/session-mux/index.ts), [tmux-pool.ts](../../../pi/extensions/session-mux/tmux-pool.ts)):** Exported synchronous `getTmuxPaneSession()`. Inside `session_shutdown`, strictly when `event?.reason === "quit" && !currentOpHandledExit && process.env.PI_MUX_RUNNER !== "1"`, swaps a ranked `_pi-mux` pane into the current slot and spawns `spawnDetachedCurrentCleanup()` to reap the parked shell pane once `pi` exits.

## Why This Works

- Writing `mux/swap-seq` from `runner.mjs` wakes the swapped-in Pi's file watcher so `parkedInMux` resets to `false` and the sidebar unpauses immediately.
- Subtracting `_pi-mux` panes before ranking `list-panes -a` prevents `switch-client` from ever entering the hidden pool session during concurrent pane exits.
- Separating `PI_MUX_RUNNER === "1"` (handled by `runner.mjs` on exit) from direct-shell `reason === "quit"` handles both launch modes without double-swapping or firing on `/reload`.

## Prevention

- Keep `runner.mjs` and `cleanup-worker.mjs` restricted to `node:*` built-in imports only, and clear every `PI_MUX_*` handoff variable (`PI_MUX_READY_FILE`, `PI_MUX_RUNNER`, `PI_MUX_AGENT_DIR`) from `runner.mjs`'s own `process.env` before any fallback shell runs.
- Always exclude `_pi-mux` pane IDs when querying server-wide `tmux list-panes -a` for visible focus targets.
- Test real `tmux -L <socket>` servers across all three close topologies (pool swap, multi-window exit, sole-pane shell) alongside mocked unit tests; see [Session-Mux Lazy Session Flushing, Close Fallback, and Archive SIGTERM Race](../logic-errors/session-mux-lazy-flush-and-close-fallback.md).

## References

0
