---
title: Session-Mux Spawn Rollback, Shutdown Abort, and Ready-Env Leak
category: logic-errors
module: pi/extensions/session-mux/index.ts
tags: [session-mux, tmux, runner, lifecycle, cleanup, abort-signal]
problem_type: logic-error
date: 2026-12-18
---

# Session-Mux Spawn Rollback, Shutdown Abort, and Ready-Env Leak

## Problem

Three lifecycle ordering leaks surrounded `spawnInPoolAndSwap` in `session-mux`: failed new-session spawns left empty header-only `.jsonl` files on disk, shutting down mid-spawn left unswapped panes stranded in `_pi-mux`, and exiting `pi` into a fallback shell leaked `PI_MUX_READY_FILE` to unrelated future `pi` processes.

## Symptoms

- Repeated failed opens created multiple 157-byte session `.jsonl` files in `~/.pi/agent/sessions/...`.
- Exiting a visible swapped pane (`runner.mjs`) into its fallback interactive `SHELL` and running `pi` manually wrote a leftover 0-byte marker in `~/.pi/agent/mux/ready/`.
- Closing or switching away while a background spawn was still starting waited out the full timeout instead of cancelling and killing the unswapped pane.

## What Didn't Work

- Deleting `opts.sessionFile` inside `spawnInPoolAndSwap()` on error would destroy existing user session files when a `resume` switch fails or times out.
- Deleting `process.env.PI_MUX_READY_FILE` at the top of `runner.mjs` (alongside `PI_MUX_ENV_FILE`) would strip the ready-file path before spawning `pi`, breaking readiness signaling.

## Solution

1. **Caller-scoped rollback and single-flight guard:** Added `runTmuxSpawnAndSwap(opts, createdSessionFile?)` in [index.ts](../../../pi/extensions/session-mux/index.ts) using an `activeSpawnController` `AbortController`. Only brand-new or newly branched paths (`createNewSessionInDir`, `runCurrentSessionOp`, `session_before_switch` `"new"`, and `session_before_fork`) pass `createdSessionFile` so failed or duplicate calls unlink only newly flushed `.jsonl` files, while `resume` callers pass nothing.
2. **Shutdown cancellation and stale marker sweep:** `session_shutdown` calls `activeSpawnController?.abort()`, and `waitForReadyOrPromptAsync` in [tmux-pool.ts](../../../pi/extensions/session-mux/tmux-pool.ts) listens for `AbortSignal` to kill the unswapped pane immediately. `spawnInPoolAndSwap` also sweeps ready markers older than 60 seconds.
3. **Post-spawn env clear:** [runner.mjs](../../../pi/extensions/session-mux/runner.mjs) runs `delete process.env.PI_MUX_READY_FILE;` immediately after `const child = spawn(cmd, args, { stdio: "inherit" })`.

## Why This Works

- `child` inherits the environment snapshot at `spawn()` time, so deleting `PI_MUX_READY_FILE` on the very next statement leaves `pi` intact while preventing the later `spawnSync(shell, ["-i"])` fallback shell from inheriting a stale marker path.
- Separating newly created files from resumed session files at the `index.ts` call sites lets `flushSessionFile()` persist `parentSession` before spawning without risking existing transcripts on failure.
- Passing `AbortSignal` into `waitForReadyOrPromptAsync` resolves the ready wait immediately upon shutdown rather than leaving orphaned processes in `_pi-mux`.

## Prevention

- Never clean up `sessionFile` inside shared `tmux-pool.ts` helpers; keep deletion scoped strictly to freshly flushed paths at the caller.
- Always clear one-shot child handoff env vars (`PI_MUX_READY_FILE`) after `spawn()` returns, not before spawning the primary child and not only on child exit.
- Companion startup prompt behavior is documented in [Pi Session-Mux Hidden Tmux Startup Prompts and project_trust Contract](../integration-issues/pi-session-mux-hidden-tmux-startup-prompts.md), and close/lazy-flush/runner exit invariants in [Session-Mux Lazy Session Flushing, Close Fallback, and Archive SIGTERM Race](./session-mux-lazy-flush-and-close-fallback.md) and [Session-Mux Runner Exit Ranking and Direct-Shell Quit Swapping](../integration-issues/session-mux-runner-exit-and-direct-shell-quit.md).

## References

1
