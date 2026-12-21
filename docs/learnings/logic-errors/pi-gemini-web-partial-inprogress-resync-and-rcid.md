---
title: Gemini-Web In-Progress Partial Replies and Stale latestRcid Resync
category: logic-errors
module: pi/extensions/gemini-web/web-chats.ts
tags: [pi-extensions, gemini-web, web-chats, resync, in-progress, rcid, state-machine]
problem_type: logic-error
date: 2026-12-21
---

# Gemini-Web In-Progress Partial Replies and Stale latestRcid Resync

## Problem

Materializing or reopening an active Gemini Web chat (`in_progress: true`) that already emitted partial text or thinking permanently skipped the finished reply on reopen, while `onTurnEnd` dropped `latestRcid` when advancing web-chat bindings.

## Symptoms

- Opening a running chat with partial assistant text or thinking saved that incomplete turn with `stopReason: "stop"` and advanced `lastRid`/`lastRcid`, so reopening after completion returned zero delta turns and hid the real final reply.
- Once trailing in-progress turns were left incomplete on Turn 2+, reopening matched Turn 1's `lastRid` with `skipFirstUser: false` and duplicated Turn 2's pending user message.
- Calling `advanceBindingAfterPiTurn` with only `latestRid` wiped `lastRcid` (or both IDs when the poll was stale); simply keeping `state.latestRcid` when `remote.latestRid` changed would attach the prior turn's `rcid` to a new in-progress turn.

## What Didn't Work

- Gating `hasAssistant` on `!assistant.trim() && !thought.trim()` only handled zero-output running turns, failing whenever Gemini Web streamed partial drafts before finishing.
- Carrying `remote.latestRcid || state.latestRcid` across `applyRemoteStatus` updates risks pairing a new `remote.latestRid` with a previous turn's `rcid`.

## Solution

1. **Treat trailing `inProgress` turns as incomplete ([web-chats.ts](../../../pi/extensions/gemini-web/web-chats.ts)):**
   - Set `hasAssistant = !(inProgress && isLast)` in both flat and role-tagged pair branches, and skip trailing standalone `role === "assistant"` turns while `inProgress` is true.
   - Skip turns where `!turn?.hasAssistant` in `findLatestIds()` so `PUT /v1/sessions` and local bindings stay anchored at the last completed turn.
2. **Avoid duplicating pending user messages on resync ([web-chats.ts](../../../pi/extensions/gemini-web/web-chats.ts)):** In `findSyncPlan()`, when `binding.lastRid` matches completed turn `i`, check if `hasPendingLocalUser` matches `remoteTurns[i + 1].user` and return `{ startIndex: i + 1, skipFirstUser: true }`.
3. **Track and reset `latestRcid` atomically ([status.ts](../../../pi/extensions/gemini-web/status.ts), [index.ts](../../../pi/extensions/gemini-web/index.ts)):**
   - Add `latestRcid: string` to `GeminiWebUiState` and pass `{ latestRid: uiState.latestRid, latestRcid: uiState.latestRcid }` into `advanceBindingAfterPiTurn`.
   - In `applyRemoteStatus()`, when `remote.latestRid && remote.latestRid !== state.latestRid`, assign `remote.latestRcid` directly (even if empty) instead of falling back to `state.latestRcid`.

## Why This Works

Remote streams can emit partial content while `in_progress` is still true, so completion must be driven strictly by `!inProgress` on the trailing turn rather than non-empty text. Pairing `skipFirstUser: true` with `lastRid` matching prevents duplicate user turns when completing an already-appended prompt, and clearing stale `latestRcid` on `latestRid` transitions prevents cross-turn cursor corruption.

## Prevention

- Test `inProgress: true` with non-empty partial `assistant` and `thought` on Turn 2+, verify `PUT /v1/sessions` anchors to Turn 1's `rid`/`rcid`, reopen after completion checking exact role sequence `["user", "assistant", "user", "assistant"]`, and assert `latestRcid` resets when `latestRid` advances with empty `latest_rcid` in [gemini-web.test.mjs](../../../pi/extensions/gemini-web/tests/gemini-web.test.mjs).
- Related modules: [Pi Gemini-Web Post-Stream Cloud Subagents Outlive agent_settled](./pi-gemini-web-post-stream-cloud-busy-and-unread-done.md) and [Gemini-Web Session Upsert Mode, Empty-Pool Guards, and Exchange-Ordinal Parity](../integration-issues/pi-gemini-web-session-upsert-mode-and-ordinal-parity.md).

## References

0
