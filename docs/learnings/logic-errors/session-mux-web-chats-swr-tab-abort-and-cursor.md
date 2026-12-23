---
title: SessionMuxPicker Web-Chats SWR Tab Abort and Pre-Fetch Cursor Snap
category: logic-errors
module: pi/extensions/session-mux/switcher.ts
tags: [pi-extensions, session-mux, web-chats, stale-while-revalidate, abort, tab, concurrency]
problem_type: logic-error
date: 2026-12-22
---

# SessionMuxPicker Web-Chats SWR Tab Abort and Pre-Fetch Cursor Snap

## Problem

Adding automatic background live revalidation (`refresh: false` followed by `refresh: true`) to `SessionMuxPicker` web-chats mode exposed two async race bugs during `Tab` account cycling and slow refreshes.

## Symptoms

- Pressing `Tab` while the initial `refresh: false` request was still in flight (when `mode.accounts` was empty) aborted the request, set `mode.loading = false`, and fell into `else if (wasLoading)` without restarting—leaving the picker stuck empty until manual `r`.
- Moving the highlight with `j`/`k` while a background `refresh: true` or manual refresh was in flight snapped selection back to the pre-fetch row when the response resolved.

## What Didn't Work

- Calling `#abortWebChatsFetch()` unconditionally at the top of the `Tab`/`Shift+Tab` handler before checking whether there was more than one account filter option to cycle.
- Capturing `preserveCid = mode.filtered[mode.selectedIndex]?.cid` before calling `bridge.listChats()`.

## Solution

1. **Return early on `Tab` when `options.length <= 1` ([switcher.ts](../../../pi/extensions/session-mux/switcher.ts)):** Compute `const options: (number | null)[] = [null, ...mode.accounts];` first and return immediately when `options.length <= 1`, leaving the in-flight initial fetch untouched.
2. **Read `preserveCid` inside `.then()` ([switcher.ts](../../../pi/extensions/session-mux/switcher.ts)):** Resolve `const preserveCid = current.filtered[current.selectedIndex]?.cid;` right before calling `#refilterWebChatsMode(current, current.query, preserveCid)` so user movement during an async refresh is preserved.
3. **Retain cached rows on background errors ([switcher.ts](../../../pi/extensions/session-mux/switcher.ts)):** When `opts?.backgroundRevalidate && current.items.length > 0`, clear `current.error` and display a footer notice instead of replacing cached rows with an error screen.

## Why This Works

Account cycling is a no-op when only `All` exists, so aborting in-flight discovery destroys the only request that can populate `mode.accounts`. Reading selection state at commit time rather than request-start time keeps background revalidation non-disruptive during live navigation.

## Prevention

- Assert pressing `Tab` while initial `listChats` is pending (`accounts` empty) keeps `signal.aborted === false`, and test SWR auto-revalidation, background-error cache preservation, and per-account `Tab` retry on failed accounts in [session-mux.test.mjs](../../../pi/extensions/session-mux/tests/session-mux.test.mjs).

## References

0
