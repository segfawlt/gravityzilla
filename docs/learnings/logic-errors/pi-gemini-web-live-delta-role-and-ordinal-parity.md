---
title: Gemini-Web Live-Pane Role-Tagged Delta Sync and Exchange-Count Parity
category: logic-errors
module: pi/extensions/gemini-web/index.ts
tags: [pi-extensions, gemini-web, session-mux, reconcile, ordinals, recovered-user, session-reuse]
problem_type: logic-error
date: 2026-12-22
---

# Gemini-Web Live-Pane Role-Tagged Delta Sync and Exchange-Count Parity

## Problem

Opening or re-selecting a bound Gemini Web session in Pi skipped new web-authored user prompts, failed to wake dormant restored panes with deltas, and risked poisoning `lastRemoteTurns` and `findLatestAnchor()` once `role: ""` transcripts were fetched.

## Symptoms

- `session-mux` skipped `openOrMaterializeChat()` whenever `findLiveBySessionFile()` matched any entry (including dormant `pid <= 0` placeholders), while live panes reconciled only `role: "assistant", tail: 20` without `account`.
- Switching bound reconciles to `role: ""` returned both user and assistant messages (~2× exchanges); passing `transcriptPlan.remoteTurns` into `lastRemoteTurns` suppressed `latestStatusTurns > nextAnchor.lastRemoteTurns` until the chat doubled.
- Storing recovered web prompts under `gemini-web:recovered` with `details.role: "user"` risked letting `findLatestAnchor()` anchor on a user message when `planTasksTurn()` ran without `context` projection, or letting `extractLatestReplyText()` return a user prompt on `/gw save`.
- Updating `gemini-web-chats.json` after `await loadWebChatsModule()` without `isStale()` or pairing `latestStatusRid` with an old `lastRcid` could corrupt binding cursors across rapid session switches.

## What Didn't Work

- Restricting binding reconciliation to `selected(ctx) || binding.inProgressOnOpen` left bound chats stale whenever another provider model was temporarily active.
- Taking `Math.max(nextAnchor.lastRemoteTurns, transcriptPlan.remoteTurns, latestStatusTurns)` mixes message counts (`role: ""`) with exchange counts (`read_chat_status`).

## Solution

1. **Gate live-pane shortcuts on `pid > 0` and emit explicit reconcile ([index.ts](../../../pi/extensions/session-mux/index.ts)):** Only skip `openOrMaterializeChat()` when `liveHit && liveHit.pid > 0`, and emit `gemini-web:reconcile` when re-selecting the already-current pane.
2. **Isolate `details.role === "user"` across all consumers ([recovery.ts](../../../pi/extensions/gemini-web/recovery.ts), [session.ts](../../../pi/extensions/gemini-web/session.ts), [commands.ts](../../../pi/extensions/gemini-web/commands.ts), [index.ts](../../../pi/extensions/gemini-web/index.ts)):**
   - Pair preceding remote `user` turns onto `RecoveredTurn.userText`, skipping matches against `pendingLocalUserText` so Pi-submitted prompts are not duplicated.
   - Skip `details.role === "user"` in `findLatestAnchor()`, `extractBranchLocalAssistantState()`, and `extractLatestReplyText()`, while mapping `rec?.role === "user"` to OpenAI role `"user"` in `toOpenAIMessage()` and `pi.on("context")` so `canReuseSessionTail()` keeps reusing `sessionId`.
3. **Keep `lastRemoteTurns` in exchange units and update bindings atomically ([index.ts](../../../pi/extensions/gemini-web/index.ts)):**
   - Compute `remoteExchangeCount = binding ? tx.turns.filter((t) => !t.role || t.role === "assistant").length : (transcriptPlan.remoteTurns ?? 0)`.
   - Re-check `if (!isStale())` after dynamic `loadWebChatsModule()`, pair `lastRid`/`lastRcid` strictly from `transcriptPlan` (preserving prior pair when empty), and emit paired user+assistant recovered messages in a single `try/catch`.

## Why This Works

Mixing message-level counts with exchange-level counts breaks monotonic watermark checks, and overloading a custom entry type for both user and assistant messages requires every anchor, reply-extractor, and context-projection reader to branch on `details.role`.

## Prevention

- Test `gemini-web:reconcile` on a bound branch viewing another provider model, asserting `account=1`, no `role=assistant` filter, paired user+assistant emission, exact `lastRemoteOrdinal` exchange count, and `planTasksTurn()` session reuse in [gemini-web.test.mjs](../../../pi/extensions/gemini-web/tests/gemini-web.test.mjs).
- Related resync lesson: [Gemini-Web In-Progress Partial Replies and Stale latestRcid Resync](./pi-gemini-web-partial-inprogress-resync-and-rcid.md).

## References

0
