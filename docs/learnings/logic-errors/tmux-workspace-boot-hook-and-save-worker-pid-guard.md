---
title: Guard tmux workspace auto-save hooks with @pi_mux_workspace_restored and daemon PID binding
category: logic-errors
module: pi/extensions/session-mux/tmux-workspace.mjs
tags: [tmux, session-mux, hooks, concurrency, debounce, kill-server]
problem_type: logic-error
date: 2026-12-21
---

# Guard Tmux Workspace Auto-Save Hooks With `@pi_mux_workspace_restored` and Daemon PID Binding

## Problem

Event-driven tmux workspace snapshots under `pi/extensions/session-mux/tmux-workspace.mjs` lost saved multi-session layouts when one-off sessions (`new-session -d`, `new-session -s custom`, `new-session 'sleep 3'`) started before an unrelated server on the same socket.

## Symptoms

In the live `tmux -L` E2E guard sequence, `workspace.json` still had 2 sessions after `kill-server` and after Guard checks 1–3 (`skip_save=1`), but after Guard check 4 (`denied.conf`, without `@pi_mux_workspace_allow_socket`) `workspace.json` was overwritten with a single empty session `["0"]`.

## What Didn't Work

- Relying solely on a 750 ms debounce plus rejecting `0`-window snapshots stopped `session-closed` during `kill-server`, but did not stop boot-time layout/select hooks from spawning a save worker before `on-new-session` finished setting `@pi_mux_workspace_skip_save`.
- Suppressing `scheduleTmuxWorkspaceSave` inside `handleOnNewSession` alone still left the parallel `window-layout-changed` hook racing ahead of `on-new-session` and surviving `kill-server` as a detached worker.

## Solution

1. Split the tmux `if-shell -F` guard into `NEW_SESSION_GUARD_EXPR` (for `after-new-session`) and `SAVE_HOOK_GUARD_EXPR` (for all 13 save hooks), requiring `#{==:#{@pi_mux_workspace_restored},1}` on every save hook so boot hooks never fork until `on-new-session` finishes deciding whether to restore or set `@pi_mux_workspace_skip_save`.
2. Bind `runSaveWorker` to the tmux daemon PID (`display-message -p "#{pid}"`) captured at worker start and re-checked right before calling `saveTmuxWorkspaceSnapshot`, aborting if the server exited or restarted.
3. Enforce the socket allowlist (`default` or `@pi_mux_workspace_allow_socket == 1`) inside non-forced `saveTmuxWorkspaceSnapshot` as well as in the hook expression.

```js
const NEW_SESSION_GUARD_EXPR =
	"#{&&:#{!=:#{@pi_mux_workspace_restoring},1},#{&&:#{!=:#{@pi_mux_workspace_skip_save},1},#{||:#{==:#{b:socket_path},default},#{==:#{@pi_mux_workspace_allow_socket},1}}}}";
const SAVE_HOOK_GUARD_EXPR =
	"#{&&:#{==:#{@pi_mux_workspace_restored},1},#{&&:#{!=:#{@pi_mux_workspace_restoring},1},#{&&:#{!=:#{@pi_mux_workspace_skip_save},1},#{||:#{==:#{b:socket_path},default},#{==:#{@pi_mux_workspace_allow_socket},1}}}}}";
```

## Why This Works

Tmux executes `after-new-session` and layout/focus hooks concurrently via `run-shell -b`, and detached Node workers outlive `tmux kill-server`. Gating save hooks on `@pi_mux_workspace_restored == 1` eliminates boot-time save races, and checking `#{pid}` across the debounce window guarantees a worker from a dead server can never snapshot a newly booted server reusing the same socket path.

## Prevention

Run the guard-check sequence in `pi/extensions/session-mux/tests/session-mux.test.mjs` (`new-session -d`, `-s custom`, `'sleep 3'`, and denied custom socket followed by `assert.equal(readTmuxWorkspaceSnapshot(agentDir).sessions.length, 2)` and real auto-restore). Use `0o700` `TMUX_TMPDIR` so test sockets stay hermetic.

## References

0
