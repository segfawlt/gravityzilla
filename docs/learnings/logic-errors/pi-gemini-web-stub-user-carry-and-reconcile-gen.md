---
title: Gemini-Web Stub User-Turn Carry, Reconcile Generation Queuing, and Anchor Clobber Guard
category: logic-errors
module: pi/extensions/gemini-web/recovery.ts
tags: [pi-extensions, gemini-web, reconcile, concurrency, recovery, action-card, branch-gen]
problem_type: logic-error
date: 2026-12-23
---

# Gemini-Web Stub User-Turn Carry, Reconcile Generation Queuing, and Anchor Clobber Guard

## Problem

Three subtle state-machine defects surfaced while suppressing Gemini Web `action_card_content` confirmation stubs and adding explicit reload/action triggers (`Alt+R`, `/gw sync`, clickable action bar).

## Symptoms

- Skipping an `action_card_content` confirmation stub in `planTranscriptRecovery` with a plain `continue` dropped the preceding `userText` when the next real assistant turn arrived without its own intervening `user` entry.
- Calling `reconcileRemoteRun` after `session_tree` or `session_start` bumped `branchGen` queued the new branch's request while `reconcileInFlight` was still true, then exited the loop on `startGen === branchGen` and dropped the new branch's reconcile; overlapping same-branch manual syncs also queued duplicate fetches and double `"already up to date"` toasts.
- Invoking `/gw chats` via the action bar or `Alt+Space` when `session-mux` did not handle `session-mux:open-web-chats` ran with an `ExtensionContext` lacking `switchSession` and `newSession`, falling through to `persistRunAnchor({ sessionId: cid, cid })` and overwriting the current branch's `gemini-web:run` anchor with the foreign chat's ID.

## What Didn't Work

- Checking only `startGen === branchGen` in the `reconcileRemoteRun` loop discards any request queued for the newer branch during an aborting pass.
- Relying on `runGwCommand("chats", ctx)` falling back to `persistRunAnchor` assumes every caller supplies a command context with `switchSession` or `newSession`.

## Solution

1. **Carry `pendingStubUserText` across skipped stubs** in [recovery.ts](../../../pi/extensions/gemini-web/recovery.ts): keep `let pendingStubUserText = ""` across candidates, record `userText` when skipping a new stub via `isActionCardConfirmationStub`, clear it when skipping a known `rid` carrying its own `userText`, and attach `userText || pendingStubUserText` to the next non-stub assistant turn while preserving `latestRid`/`latestRcid` from `assistantTurns`.
2. **Track `activeReconcileGen` and `queuedReconcileGen` independently** in [index.ts](../../../pi/extensions/gemini-web/index.ts):
   - Coalesce same-branch manual sync clicks (`activeReconcileGen === branchGen && incoming.reason === "manual" && !incoming.preFetchedStatus && syncingInFlight && !queuedReconcile`) onto the in-flight promise.
   - Replace stale queued requests when `queuedReconcileGen !== branchGen`, and continue the loop whenever `queuedReconcileGen === branchGen` so new-branch reconciles run instead of being dropped.
   - Reset `queuedReconcileGen = -1` and `syncingInFlight = false` on `session_start`, `session_tree`, and `session_shutdown`, and refresh `syncActionBar(ctx)` after `syncBranchAnchorAndReconcile` so `hasChat` never stays stale.
3. **Fail safely when chat switching is unavailable** in [index.ts](../../../pi/extensions/gemini-web/index.ts): in `runGwCommand`, if neither `switchSession` nor `newSession` exists on `selectCtx`, notify `"Run /gw chats from the command bar to switch sessions."` and return before `persistRunAnchor`.

## Why This Works

Decoupling the queued request's generation from the loop's initial generation guarantees aborted old-branch passes cleanly hand off to the new branch. Carrying `pendingStubUserText` keeps remote user prompts intact when Gemini Web emits intermediate auto-allowed confirmation turns, and returning early before `persistRunAnchor` preserves branch anchor integrity when invoked from non-command UI surfaces.

## Prevention

- Assert in [gemini-web.test.mjs](../../../pi/extensions/gemini-web/tests/gemini-web.test.mjs) that a real reply immediately following a confirmation stub inherits the preceding `user` turn (`planMixed.turns[0].userText === "Run summary"`), while stub-only transcripts return `kind: "none"` with `latestRid` advanced.
- Related: [Gemini-Web Live-Pane Role-Tagged Delta Sync and Exchange-Count Parity](./pi-gemini-web-live-delta-role-and-ordinal-parity.md).

## References

0
