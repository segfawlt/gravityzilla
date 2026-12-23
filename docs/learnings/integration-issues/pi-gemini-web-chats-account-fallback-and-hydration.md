---
title: Gemini-Web Single-Account Chat Fallback, Temporary Tasks Visibility, and Safe Hydration
category: integration-issues
module: pi/extensions/gemini-web/web-chats.ts
tags: [pi-extensions, gemini-web, geminiweb2api, chats, multi-account, sqlite-cache, hydration, pins]
problem_type: integration-issue
date: 2026-12-22
---

# Gemini-Web Single-Account Chat Fallback, Temporary Tasks Visibility, and Safe Hydration

## Problem

Three cross-repo bugs in `GET /v1/chats` listing and caching caused `/u/1` refreshes to pollute `/u/0`, kept older temporary-flagged Pi Tasks threads invisible, and risked clobbering cached transcripts or pinned flags during list refreshes.

## Symptoms

- Switching to `/u/1` and refreshing in Pi moved refreshed `/u/1` rows into `/u/0` and left stale `/u/1` rows behind because single-account live `GET /v1/chats?account=1&cached=false` omitted per-item `account` and `parseChatSummary()` defaulted missing `account` to `0`.
- Nine readable `pi-gw-*` Tasks threads (`frame0[5] == 2` from historical `temporary_tasks: true` defaults) were absent from `MaZiqc` sidebar listings even though `GET /v1/chats/{cid}` still returned up to 80 turns.
- Unpinned chats stayed pinned indefinitely in `chat_index.sqlite`, whereas naive pin demotion on an empty upstream response would wipe every pin for that account.
- Hydrating missing titles for tracked sessions with `limit=50` and `is_pinned=False` into `upsert_chat()` risked truncating >50-turn cached chats, resetting `is_pinned`, and hiding live chats on transient RPC errors.

## What Didn't Work

- Reading `cached=true` alone whenever it returned non-empty rows kept stale sidebar snapshots and stale pins frozen indefinitely.
- Checking `sum(1 for c in fetched if c.is_pinned) < eff_limit` without `bool(fetched)` demoted all cached pins when upstream returned `[]`.
- Catching broad `(GeminiRPCError, RuntimeError)` to mark `dead_cids` dropped valid tracked threads during transient network or challenge failures.

## Solution

1. **Inherit top-level `account` in `web-chats.ts` ([web-chats.ts](../../../pi/extensions/gemini-web/web-chats.ts)):**
   - Pass `opts?.account` into `parseChatListResponse(json, cached, opts?.account)` and compute `fallbackAccount` from `obj.account` or `requestedAccount`.
   - Pass `fallbackAccount` into `parseChatSummary(raw, fallbackAccount)` so single-account responses without per-item `account` retain their true `/u/<N>` slot.
2. **Guard pin demotion and hydration in `geminiweb2api` (`server.py`, `chat_index.py`):**
   - Set `sync_all_pins = bool(fetched) and sum(1 for c in fetched if c.is_pinned) < eff_limit` on non-empty upstream responses before calling `upsert_summaries(..., sync_all_pins=...)`.
   - Merge tracked `sessions.json` conversations across all four `/v1/chats` paths, skipping active generations, fetching with `limit=200`, calling `_record_challenge_error()` on `GeminiChallengeRequiredError`, and marking `dead_cids` only on `GeminiRPCError.code == 5` or empty transcripts.
   - Preserve `is_pinned`, take `max(prev_meta.timestamp, st.updated_at)`, and call `touch_conversation()` instead of `upsert_chat()` whenever `prev_turn_count > len(turns)`.

## Why This Works

Single-account REST responses carry account identity at the envelope level rather than per row, so clients must propagate the envelope account before keying items by `${account}:${cid}`. Hydration is a metadata enrichment step, not a full sync, so it must preserve pins, timestamps, and longer cached transcripts and treat non-404 failures as transient.

## Prevention

- Test single-account `listChats({ account: 1, refresh: true })` against a payload omitting per-item `account` in [gemini-web.test.mjs](../../../pi/extensions/gemini-web/tests/gemini-web.test.mjs).
- Test `sync_all_pins` on empty vs non-empty upstream responses and transient `RuntimeError` during hydration in `geminiweb2api/tests/test_sessions_put_and_all_accounts.py`.
- Related cross-repo contract lesson: [Gemini-Web Session Upsert Mode, Empty-Pool Guards, and Exchange-Ordinal Parity](./pi-gemini-web-session-upsert-mode-and-ordinal-parity.md).

## References

0
