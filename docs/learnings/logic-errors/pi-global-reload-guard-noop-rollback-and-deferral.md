---
title: "Pi global /reload guard rollback on early no-op reload and idle deferral boundaries"
category: logic-errors
module: pi/extensions/session-mux/index.ts
tags: [pi-extensions, session-mux, reload, concurrency, globalThis, compaction, unread-done]
problem_type: logic-error
date: 2026-12-21
---

# Pi global /reload guard rollback on early no-op reload and idle deferral boundaries

## Problem

Broadcasting `/reload` across open `session-mux` panes via `mux/reload-seq` and `pi.sendUserMessage("/sessions --reload-local", { expandPromptTemplates: true })` introduces three subtle failure modes across Pi's reload lifecycle and idle-state boundaries.

## Symptoms

- Storing the reload token or loop-suppression flag in module scope resets it when Pi's `ResourceLoader.reload()` clears the extension cache, causing recipient panes to re-broadcast and ping-pong indefinitely.
- Setting `suppressNextShutdownBroadcast = true` and advancing `lastSeenToken` before `await ctx.reload()` permanently swallows the next manual `/reload` broadcast if `InteractiveMode.handleReloadCommand()` returns early without throwing when `isStreaming` or `isCompacting` flips true.
- Deferring `/reload` only until `agent_end` fires mid-run during post-compact prompts or before `agent_settled`, while omitting `session_compact`, `session_compact_failed`, `pickerOpen`, or `remoteBusy` either cancels active UI flows or stalls deferred reloads until the next turn.
- Restoring `preservedUnreadDone` after `syncHeartbeat()` in `session_start` briefly writes `unreadDone: false` to disk during a reload.

## What Didn't Work

- Clearing `suppressNextShutdownBroadcast` only inside a `catch` block around `await ctx.reload()` or inside `session_shutdown`: `handleReloadCommand()` in Pi 1.10.0 checks `this.session.isStreaming` and `this.session.isCompacting` and returns silently after showing a warning, so neither `catch` nor `session_shutdown` runs.
- Clearing `agentRunActive` on `agent_end` instead of `agent_settled`: `agent_end` fires while `AgentSession._startRun` is still active and before deferred post-compact prompts run.

## Solution

1. Persist `{ lastSeenToken, suppressNextShutdownBroadcast, preservedUnreadDone }` in `globalThis[Symbol.for("pi.extensions.sessionMux.reloadGuard.v1")]` keyed by `${agentDir}::${instanceId}`, initializing `lastSeenToken` from disk on first boot so newly spawned panes ignore historical tokens.
2. In `--reload-local`, save `prevLastSeen = guard.lastSeenToken` before calling `await ctx.reload()`, and roll back `suppressNextShutdownBroadcast`, `lastSeenToken`, and `pendingReloadToken` inside `finally` gated on `if (!isShutDown)`.
3. Keep `agentRunActive` true until `agent_settled` or `session_shutdown`, gate `canExecuteReloadNow()` on `pickerOpen`, `agentRunActive`, `agentBusy`, `remoteBusy`, `!ctx.isIdle()`, and active switches, and retry `maybeTriggerPendingReload()` from `agent_settled` (after `markUnreadIfNotViewed`), `session_compact`, `session_compact_failed`, `gemini-web:busy`, `openSwitcher` `finally`, and switch `finally` blocks.
4. Pass `restoreUnread && !(agentBusy || remoteBusy)` directly into the initial `syncHeartbeat()` write on `session_start` when `event.reason === "reload"`.

## Why This Works

Because `globalThis[Symbol.for(...)]` survives `clearExtensionCache()`, each pane remembers the token it triggered or received across module reloads. Checking `!isShutDown` in `finally` distinguishes an aborted early return from a real reload (where Pi awaits `session_shutdown` and marks the old closure shut down before creating the new extension instance).

## Prevention

Keep regression tests in `pi/extensions/session-mux/tests/session-mux.test.mjs` covering two-pane ping-pong suppression across simulated module re-mounts, stale-token baseline ignoring on fresh boot, streaming and `gemini-web:busy` deferral, early no-op `ctx.reload()` rollback, `session_compact` and `session_compact_failed` retry, and `unreadDone` preservation across reload.

## References

0
