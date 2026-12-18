---
title: Pi Gemini-Web Post-Stream Cloud Subagents Outlive agent_settled
category: logic-errors
module: pi/extensions/gemini-web/index.ts
tags: [pi-extensions, gemini-web, session-mux, polling, agent-settled, unread-done]
problem_type: logic-error
date: 2026-12-18
---

# Pi Gemini-Web Post-Stream Cloud Subagents Outlive `agent_settled`

## Problem

Gemini Web Tasks mode often closes its initial SSE response right after posting a plan while cloud subagents continue executing autonomously. Pi immediately emits `agent_end` and `agent_settled`, clearing `WorkingStatusIndicator` and marking the `session-mux` pane idle even though background work is still running.

## Symptoms

- Pi stopped showing activity and `session-mux` cleared its busy spinner as soon as Gemini Web posted Wave 1's plan (`stopReason: "stop"`), while cloud subagents kept running and later appended continuation turns.
- When a test or older bridge server returned `404`/`503` on the initial `/v1/chats/status` probe after stream completion, unconditional retry backoff would keep timers alive after an idle turn ended.

## What Didn't Work

- Driving status purely from SSE stream events (`thinking_delta`, `text_delta`, `: keep-alive`) goes blind once the first SSE stream finishes.
- Calling `tracker.setBusy(false)` unconditionally inside `agent_end` and `agent_settled` in `session-mux` clears busy state while `gemini-web` is still monitoring active cloud subagents.

## Solution

1. **Continue bounded status polling post-stream ([gemini-web/index.ts](../../../pi/extensions/gemini-web/index.ts)):** When `onTurnEnd` sees `outcome === "done"` (or `error` with a captured `cid`), probe `/v1/chats/status` immediately. Keep polling every `4 s` only if `remote.running === true` (and stop immediately on an initial probe failure if `!remoteRunning`), showing progress in an `aboveEditor` widget (`setWidget`) and pausing timers when `mux:parked` is true.
2. **Separate local agent busy from remote cloud busy ([session-mux/index.ts](../../../pi/extensions/session-mux/index.ts)):** Track `agentBusy` and `remoteBusy` independently (`tracker.setBusy(agentBusy || remoteBusy)`), synced via `pi.events` (`"gemini-web:busy"` with `{ busy, settled }`). Defer clearing busy and marking `unreadDone` until both `agentBusy` and `remoteBusy` become `false` (passing `skipCleanCheck: true` on `settled` because Pi's last local turn already finished before cloud continuation).

## Why This Works

Decoupling Pi's local turn lifecycle from Gemini Web's remote execution lifecycle prevents premature idle transitions without mutating Pi's message transcript mid-run. Guarding the initial post-stream poll so only confirmed `remote.running === true` turns enter multi-poll backoff keeps offline/mock servers from hanging tests or leaking timers.

## Prevention

- Never mark a `session-mux` pane idle or `unreadDone` solely on `agent_end`/`agent_settled` while an external `remoteBusy` signal is active; test both `agent_settled -> gemini-web:busy(false, settled)` and `mux:parked` transitions in [gemini-web.test.mjs](../../../pi/extensions/gemini-web/tests/gemini-web.test.mjs) and [session-mux.test.mjs](../../../pi/extensions/session-mux/tests/session-mux.test.mjs).
- Related `session-mux` lifecycle invariant: [Session-Mux Unread Completion Lifecycle and Async Tmux Visibility Races](./session-mux-unread-done-and-tmux-visibility-races.md).

## References

0
