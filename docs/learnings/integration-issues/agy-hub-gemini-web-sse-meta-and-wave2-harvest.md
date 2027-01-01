---
title: agy-hub Gemini Web Tasks SSE Metadata, Post-SSE Polling, and Multi-Wave Harvesting
category: integration-issues
module: crates/agy-hub/src/providers/gemini_web.rs
tags: [agy-hub, gemini-web, geminiweb2api, sse, tasks, subagents, polling, multi-account, wave2]
problem_type: integration-issue
date: 2027-01-02
---

# agy-hub Gemini Web Tasks SSE Metadata, Post-SSE Polling, and Multi-Wave Harvesting

## Problem

Gemini Web Tasks runs inside `agy-hub` stopped right after Wave 1 thinking and displayed an empty assistant reply, even though `geminiweb2api` and the web UI completed the task with a full Wave 2 report.

## Symptoms

- Live session `sess-810` settled to `phase = "idle"` with empty assistant text, `gw_status.phase = "thinking"`, `active_cid = null`, `account = null`, and `last_request_id = "req-1"`.
- `GET /v1/requests/req-1?include_output=true` reported `state = "done"`, `chunks = 19`, `chars = 1342`, `text = ""`, and Wave 1 thoughts only.
- `GET /v1/chats/c_6caccfb808013045?account=1` contained three remote turns: `[user, assistant("", Wave 1 thoughts), assistant(8968-char report, Wave 2 thoughts)]`.

## What Didn't Work

- Reading `x-active-cid` and `x-account` solely from initial HTTP 200 response headers misses new-chat routing metadata.
- Sending `x-session-id` / `x-active-cid` / `x-account` solely as HTTP headers leaves `req-1` unlinked on `geminiweb2api`, because `ChatCompletionRequest` reads JSON body fields.
- Polling `/v1/requests/{id}` after SSE `[DONE]` stops immediately once Wave 1 closes, because the bridge marks the local stream request `done` even when remote cloud subagents keep running.
- Gating post-SSE polling on `status_needs_polling(&last_status)` skips polling whenever Wave 1 ends in `"thinking"` with zero reported subagents.
- Falling back to `?cached=true` or ignoring remote user-turn alignment during follow-up Turn 2 harvesting duplicates Turn 1's reply into Turn 2 when the bridge lags.
- Slicing raw `msgs[cur_len..]` in `open_web_chat_op` duplicates Wave 2 when reopening a chat whose multi-wave replies were already folded into one local assistant message.

## Solution

1. **Send JSON body routing fields and strip empty stubs (`plan_tasks_turn`, `run_tasks_turn`):**
   - Omit empty `User` and whitespace-only `Assistant` placeholders on `!reused_session` requests while keeping `outgoing_synced_count` equal to local `history.len()`.
   - Send `session_id`, optional `cid`, and optional integer `account` inside the JSON body alongside existing headers, and clear stale `binding.active_cid` when `!plan.reused_session`.
2. **Parse SSE comment metadata (`GwSseItem::Meta`, `parse_gw_stream_meta`, `parse_gw_status`):**
   - Extract `cid`, `request_id`/`req_id`, and `u32`-validated `account` from `: stream-open`, `: status`, and `: keep-alive` comments.
   - Return `None` from `parse_gw_status` when no status key is present so metadata-only `: status` frames never overwrite `last_status` or render `[gw:  0/0]`.
   - Derive `subagents_running` from the `subagents` list when the aggregate field is zero, and normalize empty/`"thinking"` phases to `"waiting_subagents"` when `subagents_running > 0 || awaiting_subagents`.
3. **Probe `/v1/chats/status` live on probe #0 and harvest Wave 2+ safely (`settle_post_sse`, `harvest_post_sse`):**
   - Probe `/v1/chats/status` immediately after SSE close with zero pre-sleep, falling back to `/v1/requests/{id}` on `404`/`405`/`501` only when `was_remote_running` is true.
   - Use live-only `fetch_web_chat_messages_live_for_account` (no `?cached=true` fallback) during post-SSE harvesting, and gate `compute_post_sse_harvest_delta` on `reused_session`, `expected_user_turns`, and normalized trailing remote `User` text.
   - Fold Wave 1 and Wave 2 text and thoughts into the active assistant turn via `GwEvent::TurnDelta` without overwriting `synced_message_count`.
4. **Coalesce multi-wave assistant turns on reopen and recovery:**
   - Apply `coalesce_consecutive_assistant_messages` inside `open_web_chat_op` and `reconcile_external_run_anchor_for_account`, updating empty trailing placeholders in place and preserving Wave 1 `thought` values during crash recovery.

## Why This Works

In Gemini Web Tasks mode, the local `StreamGenerate` HTTP stream tracks only Wave 1, whereas the remote `hNvQHb` chat owns cloud subagent execution and Wave 2+ replies. Capturing `cid` and `account` from SSE comments, probing `/v1/chats/status` immediately, keeping `synced_message_count` in local transcript units, and coalescing adjacent remote assistant turns aligns `agy-hub`'s single-assistant-per-turn transcript model with multi-wave remote execution.

## Prevention

- Always keep `GwChatBinding.synced_message_count` in local `SessionTranscript.messages` units; never assign remote `msgs.len()` after multi-wave harvesting.
- Never fall back to `?cached=true` during live post-SSE harvesting, and always verify remote user-turn count/text before emitting delta content on reused sessions.
- Treat `404`/`405`/`501` differently from transient `5xx`/network/non-object JSON errors on probe #0 so blips retry instead of silently dropping Wave 2.
- Related sibling note in Pi: [Pi Gemini-Web Post-Stream Cloud Subagents Outlive agent_settled](../logic-errors/pi-gemini-web-post-stream-cloud-busy-and-unread-done.md).
- Related `agy-hub` event-ordering note: [Guard Gemini Web Turn Events, Serialize Bindings Writes, and Clear Status Across Exits](../logic-errors/agy-hub-gw-event-turn-scoping-and-bindings-lock.md).

## References

0
