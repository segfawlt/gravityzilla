---
title: Gemini-Web Session Upsert Mode, Empty-Pool Guards, and Exchange-Ordinal Parity
category: integration-issues
module: pi/extensions/gemini-web/web-chats.ts
tags: [pi-extensions, gemini-web, geminiweb2api, sessions, multi-account, ordinals, wire-contract]
problem_type: integration-issue
date: 2026-12-21
---

# Gemini-Web Session Upsert Mode, Empty-Pool Guards, and Exchange-Ordinal Parity

## Problem

Three cross-repo wire-contract mismatches broke materialized web-chat continuation, disabled-account isolation, and remote cursor advancement between `gravityzilla` (`pi/extensions/gemini-web/web-chats.ts`) and `geminiweb2api` (`src/geminiweb2api/server.py`, `src/geminiweb2api/chat_index.py`).

## Symptoms

- Reopening or following up on any Alt+S materialized Gemini Web chat missed named-session lookup on `geminiweb2api` and started a brand-new remote chat instead of continuing `cid`/`rid`/`rcid`.
- When zero accounts were enabled (or >100 newer cached chats belonged to disabled accounts), `/v1/chats?all_accounts=true` either dropped enabled chats, leaked disabled-account chats, or allowed `PUT /v1/sessions` with `account: null` to bind a disabled `active` entry.
- After one `GET /v1/chats/{cid}` call on an `N`-exchange chat, `GET /v1/chats/status` failed to advance `(rid, rcid)` until the exchange count doubled to `2N`.

## What Didn't Work

- Relying on mock HTTP servers in `gemini-web.test.mjs` masked the mode bug because the mock accepted `mode: "chat"` alongside `modelId: "carbon:tasks"`, while `geminiweb2api` tests sent `"model": "m_flash"` without `:tasks`.
- Filtering `enabled_set` in Python after SQLite `LIMIT` (and guarding with `if enabled_set:`) silently dropped older enabled rows and returned unfiltered disabled rows when the enabled set was empty.
- Passing `latest_asst_idx` as a flat `[user, assistant, ...]` array index from `read_chat` clashed with `live.turns_count - 1` (exchange count) from `read_chat_status`.

## Solution

1. **Match `:tasks` session mode on upsert ([web-chats.ts](../../../pi/extensions/gemini-web/web-chats.ts)):** Send `mode: "tasks"` in `PUT /v1/sessions/{sessionId}` because `models.ts` only registers `:tasks` models, so follow-up completions always parse as `mode = "tasks"` and reopening an existing chat no longer overwrites `named_state.mode` back to `"chat"`.
2. **Block empty enabled pools on both sides ([web-chats.ts](../../../pi/extensions/gemini-web/web-chats.ts), `geminiweb2api/src/geminiweb2api/server.py`, `chat_index.py`):**
   - Filter `WHERE account IN (...)` before `LIMIT` on `cached=true&all_accounts=true` and return `accounts: [], chats: []` when no accounts are enabled.
   - Return `accounts: [], chats: []` on `cached=false&all_accounts=true` instead of falling back to `active_pool.select(override_account=None)`, and reject `PUT /v1/sessions` with HTTP `400` when `account` is omitted and no accounts are enabled.
   - In `listChats()`, skip the cold-cache `cached=false` retry when `opts?.allAccounts && page.accounts.length === 0`.
3. **Unify `turn_ordinal` to 0-based exchange count (`geminiweb2api/src/geminiweb2api/server.py`):**
   - In `read_chat`, walk `transcript.turns` counting each exchange (including failed and attachment-only turns) to match `read_chat_status`'s `live.turns_count - 1`.
   - Keep `SessionState.last_remote_ordinal = None` on `PUT /v1/sessions` (while echoing the caller's integer in the HTTP JSON response) because `web-chats.ts` sends a 1-based exchange count rather than a 0-based exchange ordinal.

## Why This Works

Named-session continuation requires `named_state.mode in (None, "", mode)`, empty-pool short-circuits must happen before any `active_pool.select()` fallback, and monotonic `turn_ordinal` comparisons in `advance_named_for_cid` only stay accurate when every writer emits the same 0-based exchange unit.

## Prevention

- Assert cross-repo request payloads explicitly (`mode: "tasks"`, `account: null` with zero enabled accounts, `all_accounts=true` with >100 disabled cached rows, and `read_chat` followed by `read_chat_status` across an intermediate failed exchange) in [gemini-web.test.mjs](../../../pi/extensions/gemini-web/tests/gemini-web.test.mjs) and `geminiweb2api/tests/test_sessions_put_and_all_accounts.py`.
- Related client sync lesson: [Gemini-Web In-Progress Partial Replies and Stale latestRcid Resync](../logic-errors/pi-gemini-web-partial-inprogress-resync-and-rcid.md).

## References

0
